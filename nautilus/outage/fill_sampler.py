import asyncio
import json
import re
from dataclasses import dataclass, field
from itertools import count

from frames import (
    EXECUTION_TIME,
    MESSAGE_TYPES,
    ORDER_REF,
    PROTOBUF_OFFSET,
    bytes_field,
    decode_order_fields,
    integer_field,
    paper_handshake,
    protobuf_fields,
    protobuf_request,
    read_frame_body,
    text_field,
    utc_stamp,
)

SAMPLER_CLIENT = 935
COMPLETED_ORDERS_CLIENT = 936
NODE_EXEC_CLIENT = 931
CUT_INTERVAL = 2.0
RESTORE_INTERVAL = 0.25
POST_NOTICE_SECONDS = 15.0
RESTORE_TIMEOUT = 150.0
REQUEST_TIMEOUT = 2.0
LATE_REPLY_SECONDS = 2.0
MAX_EXECUTION_REQUESTS = 16


async def sample_fill_race(directory, account):
    if not re.fullmatch(r"DU[0-9]+", account):
        raise ValueError("expected paper account")
    with (directory / "fill-race.jsonl").open("w") as output:

        def record(kind, **fields):
            print(
                json.dumps({"time": utc_stamp(), "kind": kind, **fields}).replace(account, "DU***"),
                file=output,
                flush=True,
            )

        sampler = FillRaceSampler(directory, account.encode("ascii"), record)
        try:
            await sampler.run()
        except asyncio.CancelledError:
            record("stopped", reason="observer_exited")
            raise


@dataclass
class PendingRequest:
    deadline: float
    timed_out: bool = False


@dataclass
class SamplingLane:
    name: str
    client_id: int
    limit: int
    writer: asyncio.StreamWriter | None = None
    pending: dict[int, PendingRequest] = field(default_factory=dict)


class FillRaceSampler:
    def __init__(self, directory, account, record):
        self.directory = directory
        self.account = account
        self.record = record
        self.samples = count(1)
        self.restoring_at = None
        self.link_at = None
        self.link_down = False
        self.baseline = set()
        self.executions = SamplingLane("executions", SAMPLER_CLIENT, MAX_EXECUTION_REQUESTS)
        self.completed = SamplingLane("completed-orders", COMPLETED_ORDERS_CLIENT, 1)
        self.lanes = (self.executions, self.completed)

    def marked(self, name):
        return any(
            line.endswith(f" {name}")
            for line in (self.directory / "phase.log").read_text().splitlines()
        )

    def restoring(self):
        if self.restoring_at is None and self.marked("RESTORE_START"):
            self.restoring_at = asyncio.get_running_loop().time()
        return self.restoring_at is not None

    def stop_reason(self):
        now = asyncio.get_running_loop().time()
        if self.link_at is not None:
            if now >= self.link_at + POST_NOTICE_SECONDS:
                return "complete"
        elif self.restoring() and now >= self.restoring_at + RESTORE_TIMEOUT:
            return "no_1102"
        return None

    async def run(self):
        while not self.marked("FILL_RACE_ARM"):
            await asyncio.sleep(RESTORE_INTERVAL)
        tasks = [asyncio.create_task(self.run_lane(lane)) for lane in self.lanes]
        try:
            reason = await self.sample()
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
        self.record("stopped", reason=reason)

    async def run_lane(self, lane):
        while self.stop_reason() is None:
            try:
                await self.session(lane)
            except (
                OSError,
                TimeoutError,
                asyncio.IncompleteReadError,
                ValueError,
            ) as error:
                self.record("session_error", name=lane.name, reason=type(error).__name__)
                if self.link_down and self.marked("CUT") and not self.restoring():
                    self.record("sampling_paused", name=lane.name, reason="1100")
                    while not self.restoring():
                        await asyncio.sleep(RESTORE_INTERVAL)
                    self.record("sampling_resumed", name=lane.name, reason="restore_start")
                else:
                    await asyncio.sleep(RESTORE_INTERVAL if self.restoring() else CUT_INTERVAL)

    async def session(self, lane):
        reader, writer = await asyncio.wait_for(
            asyncio.open_connection("127.0.0.1", 7497), timeout=5
        )
        try:
            await asyncio.wait_for(self.handshake(reader, writer, lane), timeout=5)
            lane.writer = writer
            self.record("ready", name=lane.name, client_id=lane.client_id)
            while True:
                body = await read_frame_body(reader)
                self.receive((utc_stamp(), body), lane)
        finally:
            lane.writer = None
            for req, request in lane.pending.items():
                if not request.timed_out:
                    self.record(
                        "request_error",
                        name=lane.name,
                        sample=req,
                        req=req,
                        reason="disconnected",
                    )
            lane.pending.clear()
            writer.close()

    async def handshake(self, reader, writer, lane):
        await paper_handshake(
            reader,
            writer,
            self.account,
            lambda: self.send(
                writer,
                71,
                integer_field(1, lane.client_id),
                name="start-api",
                client_id=lane.client_id,
            ),
            lambda body: self.receive((utc_stamp(), body), lane),
        )

    async def sample(self):
        loop = asyncio.get_running_loop()
        last_sample = None
        reason = None
        while True:
            now = loop.time()
            reason = reason or self.stop_reason()
            for lane in self.lanes:
                self.expire(lane, now)
            if reason and not any(lane.pending for lane in self.lanes):
                return reason
            interval = RESTORE_INTERVAL if self.restoring() else CUT_INTERVAL
            if not reason and (last_sample is None or now >= last_sample + interval):
                self.send_sample(next(self.samples), now)
                last_sample = now
            await asyncio.sleep(0.025)

    def send_sample(self, sample, now):
        filters = integer_field(1, NODE_EXEC_CLIENT) + bytes_field(2, self.account)
        self.send_request(
            self.executions,
            sample,
            now,
            7,
            integer_field(1, sample) + bytes_field(2, filters),
        )
        self.send_request(self.completed, sample, now, 99, b"")

    def send_request(self, lane, req, now, code, payload):
        fields = {"name": lane.name, "sample": req, "req": req}
        writer = lane.writer
        if writer is None or writer.is_closing():
            self.record("request_skipped", **fields, reason="disconnected")
        elif len(lane.pending) >= lane.limit or writer.transport.get_write_buffer_size():
            self.record("request_skipped", **fields, reason="busy")
        else:
            try:
                self.send(writer, code, payload, **fields)
            except OSError:
                self.record("request_error", **fields, reason="send_failed")
                writer.close()
            else:
                lane.pending[req] = PendingRequest(now + REQUEST_TIMEOUT)

    def expire(self, lane, now):
        for req, request in lane.pending.items():
            self.mark_timeout(lane, req, request, now)
            if now >= request.deadline + LATE_REPLY_SECONDS and lane.writer:
                lane.writer.transport.abort()
                break

    def mark_timeout(self, lane, req, request, now):
        if not request.timed_out and now >= request.deadline:
            request.timed_out = True
            self.record("request_timeout", name=lane.name, sample=req, req=req)

    def send(self, writer, code, payload, **fields):
        stamp = utc_stamp()
        writer.write(protobuf_request(code, payload))
        self.record("send", time=stamp, **fields)

    def receive(self, frame, lane):
        stamp, body = frame
        code = int.from_bytes(body[:4], "big") - PROTOBUF_OFFSET
        if code not in MESSAGE_TYPES:
            return
        fields = decode_order_fields(code, body[4:])
        if code == 4 and fields["code"] in (1100, 1101, 1102):
            self.link_down = fields["code"] == 1100
        if code == 4 and fields["code"] == 1102 and self.restoring() and self.link_at is None:
            self.link_at = asyncio.get_running_loop().time()
            self.record("link_restored", time=stamp, code=1102)
        if code in (5, 11, 101):
            envelope = protobuf_fields(body[4:])
            outer_tag, account_tag = {5: (3, 12), 11: (3, 4), 101: (2, 12)}[code]
            details = protobuf_fields(envelope.get((outer_tag, 2), b""))
            fields["account"] = "DU***" if details.get((account_tag, 2)) == self.account else "-"
            fields["ref"] = text_field(details, 14 if code == 11 else 28, ORDER_REF)
            if code == 11:
                fields["executed"] = text_field(details, 3, EXECUTION_TIME)
        if code == 59:
            fields["currency"] = text_field(protobuf_fields(body[4:]), 3, rb"[A-Z]{3}")
        req = None
        if lane is self.completed and code in (101, 102):
            # These frames carry no wire request ID. This socket owns at most one request
            req = next(iter(lane.pending), None)
            fields["req"] = req
        elif lane is self.executions and code in (4, 11, 55):
            req = fields["req"]
        request = lane.pending.get(req)
        if request is not None:
            self.mark_timeout(lane, req, request, asyncio.get_running_loop().time())
            fields["late"] = request.timed_out
        self.record(
            "reply",
            time=stamp,
            name=MESSAGE_TYPES[code],
            source=lane.name,
            sample=req if request is not None else None,
            **fields,
        )
        if request is not None and code in (55, 102):
            del lane.pending[req]
            if not request.timed_out and len(self.baseline) < len(self.lanes):
                self.baseline.add(lane.name)
                if len(self.baseline) == len(self.lanes):
                    self.record("baseline_ready")
        if code == 4 and request is not None:
            del lane.pending[req]
            self.record(
                "request_error",
                name=lane.name,
                sample=req,
                req=req,
                reason="rejected",
                code=fields["code"],
            )
        if code == 4 and fields["code"] in (100, 326, 10141):
            raise ValueError("sampler request rejected")
