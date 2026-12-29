import asyncio
import json
import os
import re
import signal
import sys
from dataclasses import dataclass, field

from frames import (
    PROTOBUF_OFFSET,
    decode_order_fields,
    integer_field,
    paper_handshake,
    protobuf_request,
    read_frame_body,
    utc_stamp,
)

LISTING_REQUESTS = ((5, "reqOpenOrders"), (16, "reqAllOpenOrders"))
LISTING_CLIENTS = {"a": (941, 942), "b": (943, 944), "c": (945, 946)}
FINAL_LISTING_CLIENT = 947
LISTING_TAIL_SECONDS = 180


@dataclass
class ListingLane:
    question: str
    client_id: int
    request: int
    ready: asyncio.Event = field(default_factory=asyncio.Event)
    writer: asyncio.StreamWriter | None = None
    lost: bool = False
    sent: set[str] = field(default_factory=set)


class ListingProbe:
    def __init__(self, directory, account, output):
        self.directory = directory
        self.account = account
        self.output = output
        self.rows = []
        self.link_lost = False
        self.lanes = {
            question: [
                ListingLane(question, client_id, code)
                for client_id, (code, _) in zip(clients, LISTING_REQUESTS)
            ]
            for question, clients in LISTING_CLIENTS.items()
        }

    def record(self, kind, lane=None, **fields):
        row = {"time": utc_stamp("milliseconds"), "kind": kind, **fields}
        if lane is not None:
            row.update(client_id=lane.client_id, question=lane.question)
        self.rows.append(row)
        print(json.dumps(row), file=self.output, flush=True)

    async def run(self):
        established = self.lanes["a"] + self.lanes["b"]
        tasks = [asyncio.create_task(self.session(lane)) for lane in established]
        complete = False
        try:
            await asyncio.wait_for(asyncio.gather(*(lane.ready.wait() for lane in established)), 12)
            if self.link_lost or any(lane.writer is None for lane in established):
                self.record("failure", reason="pre_cut_sessions_unavailable")
                return False
            self.record("armed")
            while not (self.directory / "CUT").exists():
                await asyncio.sleep(0.01)
            self.record("cut")
            for lane in established:
                if not lane.lost:
                    self.send(lane, "initial")
            while not self.link_lost and not self.restoring():
                await asyncio.sleep(0.01)
            if not self.restoring():
                tasks.extend(asyncio.create_task(self.session(lane)) for lane in self.lanes["c"])
            while not (self.directory / "RESTORED").exists():
                await asyncio.sleep(0.05)
            self.record("restored")
            await asyncio.sleep(LISTING_TAIL_SECONDS)
            self.record("window_complete")
            complete = True
        except TimeoutError:
            self.record("failure", reason="pre_cut_handshake_timeout")
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            with (self.directory / "verdicts.tsv").open("w") as verdicts:
                for row in listing_verdicts(self.rows):
                    print(*row, sep="\t", file=verdicts)
        if not complete:
            return False
        final = ListingLane("final", FINAL_LISTING_CLIENT, 16)
        try:
            return await asyncio.wait_for(self.session(final), 15)
        except TimeoutError:
            self.record("failure", final, reason="final_listing_timeout")
            return False

    def restoring(self):
        return (self.directory / "RESTORE_START").exists()

    def send(self, lane, stage):
        if lane.writer is None or lane.writer.is_closing():
            self.record("failure", lane, reason="socket_unavailable", stage=stage)
            return
        try:
            lane.writer.write(protobuf_request(lane.request))
        except OSError as error:
            self.record("failure", lane, reason=type(error).__name__, stage=stage)
            lane.writer.close()
            return
        lane.sent.add(stage)
        self.record("send", lane, stage=stage, message_id=lane.request)

    async def session(self, lane):
        order_count = 0
        writer = None
        try:
            reader, writer = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", 7497), 5)
            self.record("connected", lane, restoring=self.restoring())
            await asyncio.wait_for(
                paper_handshake(
                    reader,
                    writer,
                    self.account,
                    lambda: writer.write(protobuf_request(71, integer_field(1, lane.client_id))),
                    lambda body: self.receive(lane, body),
                ),
                5,
            )
            lane.writer = writer
            self.record("ready", lane)
            lane.ready.set()
            if lane.question == "final" or (lane.question == "c" and not self.restoring()):
                self.send(lane, "initial")
            while True:
                kind = self.receive(lane, await read_frame_body(reader))
                if lane.question == "final" and "initial" in lane.sent:
                    if kind == "order":
                        order_count += 1
                    elif kind == "end":
                        self.record("final_open_order_count", lane, count=order_count)
                        return True
        except (
            OSError,
            TimeoutError,
            asyncio.IncompleteReadError,
            ValueError,
        ) as error:
            self.record("failure", lane, reason=type(error).__name__)
            return False
        finally:
            lane.ready.set()
            lane.writer = None
            if writer is not None:
                writer.close()

    def receive(self, lane, body):
        event = decode_listing_frame(body)
        if event is None:
            return None
        kind, fields = event
        self.record(kind, lane, **fields)
        code = fields.get("code")
        if lane.question in ("a", "b") and code in (1100, 2110):
            lane.lost = True
            self.link_lost = True
        if code == 1102 and lane.question == "b" and self.restoring() and lane.sent == {"initial"}:
            self.send(lane, "restore")
        if code in (100, 326, 10141):
            raise ValueError("listing session rejected")
        return kind


def decode_listing_frame(body):
    wire_id = int.from_bytes(body[:4], "big")
    message_id = wire_id - PROTOBUF_OFFSET if wire_id > PROTOBUF_OFFSET else wire_id
    if message_id == 4:
        if wire_id == 4:
            raise ValueError("unexpected text error frame in protobuf session")
        fields = decode_order_fields(4, body[4:])
        if fields["code"] == "-":
            raise ValueError("missing error code")
        return "notice", {"wire_id": wire_id, **fields}
    if message_id in (5, 53):
        return ("order" if message_id == 5 else "end"), {"wire_id": wire_id}
    return None


def listing_verdicts(rows):
    complete = any(row["kind"] == "window_complete" for row in rows)
    verdicts = []
    for question, clients in LISTING_CLIENTS.items():
        answers = [
            listing_answer(
                question,
                complete,
                [row for row in rows if row.get("client_id") == client],
            )
            for client in clients
        ]
        statuses = {status for status, _ in answers}
        status = statuses.pop() if len(statuses) == 1 else "PARTIAL"
        evidence = " / ".join(
            f"{name} (client {client}) {answer}"
            for (_, name), client, (_, answer) in zip(LISTING_REQUESTS, clients, answers)
        )
        verdicts.append((question, status, evidence))
    return verdicts


def listing_answer(question, complete, rows):
    initial = next(
        (
            i
            for i, row in enumerate(rows)
            if row.get("stage") == "initial" and row["kind"] == "send"
        ),
        None,
    )
    if initial is None:
        return "NOT RUN", "no listing sent in the target window"
    loss_code = 2110 if question == "c" else 1100
    lost = next((i for i, row in enumerate(rows) if row.get("code") == loss_code), None)
    restored = next(
        (i for i, row in enumerate(rows) if i > initial and row.get("code") == 1102),
        None,
    )
    ends = [i for i, row in enumerate(rows) if i > initial and row["kind"] == "end"]
    tail = rows[initial:]
    sends = [
        (i, row["stage"]) for i, row in enumerate(rows) if i > initial and row["kind"] == "send"
    ]
    events = []
    for i, row in enumerate(rows):
        if i == lost or i == restored:
            events.append(f"{row['code']} {row['time']}")
        elif row["kind"] == "send":
            events.append(f"{row['stage']} send {row['time']}")
        elif i in ends:
            events.append(f"OpenOrderEnd {row['time']}")
        elif i > initial and (
            row.get("code") in (1101, 2104, 2106, 2158) or row["kind"] == "failure"
        ):
            events.append(f"{row.get('code', row.get('reason'))} {row['time']}")
    evidence = f"{len(ends)} OpenOrderEnd in capture"
    if restored is not None:
        before = sum(end < restored for end in ends)
        evidence += f" ({before} before 1102, {len(ends) - before} after)"
    evidence += ". " + ", ".join(events)
    status = "PARTIAL"
    reasons = []
    if question == "c":
        if lost is None or (restored is not None and lost >= restored):
            reasons.append("2110 unconfirmed during this outage")
    elif lost is None or initial >= lost:
        reasons.append("initial listing unconfirmed in flight at 1100")
    elif any(end < lost for end in ends):
        status = "NOT RUN"
        reasons.append("initial listing completed before 1100")
    if restored is None:
        reasons.append("1102 absent")
    if question == "b" and (restored is None or sends != [(restored + 1, "restore")]):
        reasons.append("second listing not sent immediately after 1102")
    if not complete or any(row["kind"] == "failure" for row in tail):
        reasons.append("capture incomplete")
    if reasons:
        return status, evidence + ". " + ", ".join(reasons)
    return "ANSWERED", evidence


async def run_listings(directory):
    account = os.getenv("TWS_ACCOUNT", "")
    if not re.fullmatch(r"DU[0-9]+", account):
        print("Paper TWS account unusable", file=sys.stderr)
        return 2
    loop = asyncio.get_running_loop()
    loop.add_signal_handler(signal.SIGTERM, asyncio.current_task().cancel)
    try:
        with (directory / "listing-wire.jsonl").open("w") as output:
            probe = ListingProbe(directory, account.encode("ascii"), output)
            return 0 if await probe.run() else 1
    except asyncio.CancelledError:
        return 143
    finally:
        loop.remove_signal_handler(signal.SIGTERM)
