"""Replay the order and execution snapshots recorded on the fill-race socket."""

import json
import re
import sys
from collections import defaultdict
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from decimal import Decimal, InvalidOperation
from pathlib import Path
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

ORDER = re.compile(r"ORDER cut-fill-entry submit (\S+) (?:BUY|SELL) (\S+) ")
NODE_FILL = re.compile(r"FILL PROBE execution=(\S+) .* ref=(\S+)$")
IB_EXECUTION_ID = r"[0-9a-fA-F]+(?:\.[0-9a-fA-F]+)+"
EXECUTION = re.compile(rf"\bexec_id=({IB_EXECUTION_ID})(?:\s|$)")
MAX_POST_TERMINAL_WAIT = timedelta(milliseconds=500)


@dataclass
class Reply:
    req: int
    sent: datetime
    rows: list
    end: datetime | None
    late: bool


def replay(directory):
    phases = read_text(directory / "phase.log")
    markers = {}
    for line in phases.splitlines():
        stamp, _, name = line.partition(" ")
        markers[name] = stamp
    if "FILL_RACE" not in markers:
        return []

    observer = read_text(directory / "observer.log")
    entries = {reference: Decimal(qty) for reference, qty in ORDER.findall(observer)}
    node = read_text(directory / "node.log")
    try:
        frames = [
            json.loads(line) for line in read_text(directory / "fill-race.jsonl").splitlines()
        ]
        completed, executions = sampling_replies(frames)
        race = race_verdict(markers, entries, completed, executions)
        restore = restore_evidence(markers, node, frames, completed, executions)
    except (KeyError, TypeError, ValueError, InvalidOperation):
        frames = []
        race = "INCONCLUSIVE", "Fill-race capture contains an invalid record"
        restore = race
    return [
        ("Terminal row before execution", *race),
        ("Restore evidence before 1102", *restore),
        ("Node inferred fill", *inferred_verdict(entries, observer, node, frames)),
    ]


def read_text(path):
    return path.read_text() if path.exists() else ""


def sampling_replies(frames):
    return (
        request_replies(frames, "completed-orders", "CompletedOrder", "CompletedOrdersEnd"),
        request_replies(frames, "executions", "ExecutionData", "ExecutionDataEnd"),
    )


def race_verdict(markers, entries, completed, executions):
    if len(entries) != 3:
        return "INCONCLUSIVE", f"Expected 3 submitted entries, found {len(entries)}"
    if not all(marker in markers for marker in ("CUT", "RESTORE_START", "RESTORE")):
        return (
            "INCONCLUSIVE",
            "Missing cut, Wi-Fi restore start, or host restore marker",
        )
    cut = datetime.fromisoformat(markers["CUT"])
    restored = datetime.fromisoformat(markers["RESTORE"])
    refs_by_perm = defaultdict(set)
    for reply in completed + executions:
        for row in reply.rows:
            if (
                row.get("account") == "DU***"
                and row.get("ref") in entries
                and isinstance(row.get("perm_id"), int)
                and row["perm_id"] > 0
            ):
                refs_by_perm[row["perm_id"]].add(row["ref"])

    def reference(row):
        if row.get("account") != "DU***":
            return None
        ref = row.get("ref")
        if ref and ref != "-":
            return ref if ref in entries else None
        identities = refs_by_perm.get(row.get("perm_id"), set())
        if len(identities) == 1:
            return next(iter(identities))
        return None

    terminals = defaultdict(list)
    for reply in completed:
        for row in reply.rows:
            if (row["status"] == "Filled" or quantity(row.get("filled", "-")) > 0) and (
                ref := reference(row)
            ):
                terminals[ref].append(row)

    by_order = defaultdict(list)
    rows_by_request = {}
    for reply in executions:
        present = set()
        for row in reply.rows:
            if row["exec_id"] != "-" and row["client_id"] == 931 and (ref := reference(row)):
                present.add(ref)
                by_order[ref].append((datetime.fromisoformat(row["time"]), row, reply))
        rows_by_request[reply.req] = present

    evidence = defaultdict(list)
    for ref in entries:
        rows = by_order[ref]
        if ref not in terminals:
            if any(
                (when := execution_time(row.get("executed", ""))) is None or cut <= when < restored
                for _, row, _ in rows
            ):
                evidence["INCONCLUSIVE"].append(
                    f"{ref} has an in-cut or undated execution without a terminal row"
                )
            continue

        terminal = min(terminals[ref], key=lambda row: datetime.fromisoformat(row["time"]))
        terminal_at = datetime.fromisoformat(terminal["time"])
        replies = [
            reply for reply in executions if reply.sent > terminal_at and reply.end is not None
        ]
        missing = [reply for reply in replies if ref not in rows_by_request[reply.req]]
        status, reason = entry_race_verdict(terminal_at, rows, replies, missing)
        first = min(rows, key=lambda item: item[0], default=None)
        first_detail = "no matching execution row"
        if first is not None:
            at, row, reply = first
            end = f"ended at {utc_stamp(reply.end)}" if reply.end else "no end marker"
            first_detail = (
                f"first execution {row['exec_id']} in request {reply.req} at {utc_stamp(at)} "
                f"({relative_time(at, terminal_at, 'ms')} T1, {end})"
            )
        cadence = ", ".join(
            f"{name} {send_interval(stream, terminal_at)}"
            for name, stream in (
                ("executions", executions),
                ("completed orders", completed),
            )
        )
        evidence[status].append(
            f"{ref} T1 {terminal['status']} at {utc_stamp(terminal_at)}, {first_detail}, "
            f"{reason}, send cadence around T1 ({cadence})"
        )

    for status in ("OBSERVED", "INCONCLUSIVE", "NOT OBSERVED"):
        if status in evidence:
            details = " / ".join(
                f"{entry_status} {entry}" if len(evidence) > 1 else entry
                for entry_status, detail in evidence.items()
                for entry in detail
            )
            return status, details
    return "INCONCLUSIVE", "No filled terminal row during restore sampling"


def entry_race_verdict(terminal_at, rows, replies, missing):
    prior = min(
        (reply for _, _, reply in rows if reply.end is not None and reply.end <= terminal_at),
        key=lambda reply: reply.end,
        default=None,
    )
    if prior is not None:
        return (
            "NOT OBSERVED",
            f"request {prior.req} contained the entry and ended by T1",
        )

    first_at = min((at for at, _, _ in rows), default=None)
    empty = min(missing, key=lambda reply: reply.end, default=None)
    if empty is not None:
        if first_at is None or empty.end < first_at:
            return "OBSERVED", f"{reply_timing(empty)} without a row for the entry"
        return (
            "INCONCLUSIVE",
            f"{reply_timing(empty)} omitted the previously seen entry",
        )

    first = min(replies, key=lambda reply: reply.end, default=None)
    if first is None:
        return "INCONCLUSIVE", "no answered executions request sent after T1"
    wait = relative_time(first.end, terminal_at, "ms")
    bound = f"{MAX_POST_TERMINAL_WAIT.total_seconds() * 1000:.0f} ms"
    detail = f"{reply_timing(first)} ({wait} T1, bound {bound})"
    if first.end - terminal_at > MAX_POST_TERMINAL_WAIT:
        return "INCONCLUSIVE", f"first post-T1 answer exceeded bound, {detail}"
    return (
        "NOT OBSERVED",
        f"every answered post-T1 request contained the entry, {detail}",
    )


def reply_timing(reply):
    return f"request {reply.req} sent at {utc_stamp(reply.sent)} ended at {utc_stamp(reply.end)}"


def send_interval(replies, at):
    before = max((reply.sent for reply in replies if reply.sent <= at), default=None)
    after = min((reply.sent for reply in replies if reply.sent > at), default=None)
    if before is None or after is None:
        return "no bracketing sends"
    return f"{(after - before).total_seconds() * 1000:.3f} ms"


def request_replies(frames, request_name, row_name, end_name):
    sends = defaultdict(list)
    responses = defaultdict(list)
    for frame in frames:
        name = frame.get("name")
        req = frame.get("req", frame.get("sample"))
        if not isinstance(req, int) or req <= 0:
            continue
        if frame["kind"] == "send" and name == request_name:
            sends[req].append(datetime.fromisoformat(frame["time"]))
        elif (
            frame["kind"] == "reply"
            and frame.get("sample") is not None
            and name in (row_name, end_name)
        ):
            responses[req].append(frame)

    replies = []
    for req, stamps in sends.items():
        if len(stamps) != 1:
            continue
        sent = stamps[0]
        received = [
            (datetime.fromisoformat(row["time"]), row)
            for row in responses[req]
            if datetime.fromisoformat(row["time"]) >= sent
        ]
        ends = [(when, row) for when, row in received if row["name"] == end_name]
        if len(ends) > 1:
            continue
        end, late = (ends[0][0], ends[0][1].get("late", False)) if ends else (None, False)
        replies.append(
            Reply(
                req,
                sent,
                [
                    row
                    for when, row in received
                    if row["name"] == row_name and (end is None or when <= end)
                ],
                end,
                late,
            )
        )
    return sorted(replies, key=lambda reply: reply.sent)


def restore_evidence(markers, node, frames, completed, executions):
    if "RESTORE_START" not in markers:
        return "INCONCLUSIVE", "No Wi-Fi restore start marker"
    start = datetime.fromisoformat(markers["RESTORE_START"])
    notices = [
        datetime.fromisoformat(row["time"])
        for row in frames
        if row["kind"] == "link_restored" and row.get("code") == 1102
    ]
    sampler_notice = min((at for at in notices if at >= start), default=None)
    observations = []
    if sampler_notice is not None:
        first = min(
            (reply for reply in executions if reply.end is not None and reply.end >= start),
            key=lambda reply: reply.end,
            default=None,
        )
        if first is not None:
            late = " late" if first.late else ""
            observations.append(
                f"first answered sampler executions{late} {reply_timing(first)} "
                f"({relative_time(first.end, sampler_notice, 's')} sampler 1102 "
                f"at {utc_stamp(sampler_notice)})"
            )
        first_completed = min(
            (
                reply
                for reply in completed
                if reply.rows and reply.end is not None and reply.end >= start
            ),
            key=lambda reply: reply.end,
            default=None,
        )
        if first_completed is not None and (first is None or first_completed.end < first.end):
            observations.append(
                f"first data-bearing sampler completed-orders {reply_timing(first_completed)} "
                f"({relative_time(first_completed.end, sampler_notice, 's')} sampler 1102 "
                f"at {utc_stamp(sampler_notice)})"
            )
    comparison = bool(observations)
    if not comparison:
        observations.append("no sampler answer paired with 1102")

    node_notice, commission = node_restore_times(node, start)
    if node_notice is not None and commission is not None:
        comparison = True
        observations.append(
            f"first node execution-socket commission at {utc_stamp(commission)} "
            f"({relative_time(commission, node_notice, 's')} node 1102 "
            f"at {utc_stamp(node_notice)})"
        )
    elif node_notice is not None:
        observations.append(f"no node commission before node 1102 at {utc_stamp(node_notice)}")
    else:
        observations.append("no node execution-socket 1102")

    return ("INFO" if comparison else "INCONCLUSIVE"), ", ".join(observations)


def node_restore_times(node, start):
    commission = None
    for line in node.splitlines():
        stamp, _, message = line.partition(" ")
        if not message.startswith("WIRE EXEC "):
            continue
        if "type=Error " in message and "code=1102" in message.split():
            at = datetime.fromisoformat(stamp)
            if at >= start:
                return at, commission
        if commission is None and "type=CommissionReport " in message:
            at = datetime.fromisoformat(stamp)
            if at >= start:
                commission = at
    return None, None


def relative_time(at, reference, unit):
    delta = (at - reference).total_seconds()
    if delta == 0:
        return "at"
    value = abs(delta) * (1000 if unit == "ms" else 1)
    return f"{value:.3f} {unit} {'before' if delta < 0 else 'after'}"


def utc_stamp(when):
    return when.isoformat(timespec="microseconds").replace("+00:00", "Z")


def execution_time(value):
    if not value:
        return None
    fields = value.rstrip("Z").replace("-", " ", 1).split() if value[8:9] == "-" else value.split()
    try:
        time = datetime.strptime(" ".join(fields[:2]), "%Y%m%d %H:%M:%S")
        zone = ZoneInfo(fields[2]) if len(fields) == 3 and fields[2] not in ("Z", "UTC") else UTC
        return time.replace(tzinfo=zone).astimezone(UTC)
    except (ValueError, ZoneInfoNotFoundError):
        return None


def quantity(value):
    try:
        return Decimal(value)
    except InvalidOperation:
        return Decimal(0)


def inferred_verdict(entries, observer, node, frames):
    fills = [
        (line_number, match[1], match[2])
        for line_number, line in enumerate(observer.splitlines(), 1)
        if (match := NODE_FILL.search(line)) and match[2] in entries
    ]
    if not fills:
        return (
            "NOT OBSERVED",
            "Node log contains no fill event for the submitted entries",
        )
    ib_ids = {
        execution
        for line in node.splitlines()
        if " type=ExecutionData " in line
        for execution in EXECUTION.findall(line)
    }
    ib_ids.update(row["exec_id"] for row in frames if row.get("name") == "ExecutionData")
    details = []
    statuses = set()
    for line_number, trade, ref in fills:
        location = f"observer.log:{line_number}"
        if trade in ib_ids:
            status = "NOT OBSERVED"
            evidence = f"no inferred fill, IB execution ID {trade}"
        elif re.fullmatch(IB_EXECUTION_ID, trade):
            status = "INCONCLUSIVE"
            evidence = f"no matching IB execution frame for {trade} ({location})"
        else:
            status = "OBSERVED"
            evidence = f"inferred fill {trade} ({location})"
        statuses.add(status)
        details.append(f"{ref} {status} {evidence}")

    status = next(
        status for status in ("OBSERVED", "INCONCLUSIVE", "NOT OBSERVED") if status in statuses
    )
    return status, " / ".join(details)


if __name__ == "__main__":
    for question, status, evidence in replay(Path(sys.argv[1])):
        print(f"VERDICT\t{question}\t{status}\t{evidence}")
