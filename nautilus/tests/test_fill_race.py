import json
import subprocess
import unittest
from datetime import datetime, timedelta
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory

from fill_race import inferred_verdict, race_verdict, replay, sampling_replies
from saved_logs import require_observer

ACCOUNT = b"DU" + b"0" * 7
REFS = tuple(f"O-20261208-104024-001-000-{i}" for i in range(1, 4))
ENTRIES = dict.fromkeys(REFS, Decimal("20000"))
EXEC = "00001111.00000124.01.01"
START = datetime.fromisoformat("2026-12-08T10:42:37Z")
MARKERS = {
    "FILL_RACE": "2026-12-08T10:39:07Z",
    "CUT": "2026-12-08T10:40:31Z",
    "RESTORE_START": "2026-12-08T10:42:37.000000Z",
    "RESTORE": "2026-12-08T10:42:38Z",
}


def stamp(milliseconds):
    return (
        (START + timedelta(milliseconds=milliseconds))
        .isoformat(timespec="microseconds")
        .replace("+00:00", "Z")
    )


def frame(milliseconds, kind, **fields):
    return {"time": stamp(milliseconds), "kind": kind, **fields}


def sample(number, offset, *, terminal=False, execution=False, partial=False):
    def record(at, kind, name, **fields):
        return frame(offset + at, kind, name=name, sample=number, req=number, **fields)

    identity = {"account": "DU***", "ref": REFS[0], "perm_id": 41}
    rows = [
        record(0, "send", "executions"),
        record(1, "send", "completed-orders"),
    ]
    if terminal or partial:
        rows.append(
            record(
                4,
                "reply",
                "CompletedOrder",
                status="Cancelled" if partial else "Filled",
                filled="10000" if partial else "20000",
                **identity,
            )
        )
    rows.append(record(6, "reply", "CompletedOrdersEnd"))
    if execution:
        rows.append(
            record(
                8,
                "reply",
                "ExecutionData",
                client_id=931,
                filled="20000",
                exec_id=EXEC,
                executed="20261208-10:42:20Z",
                **identity,
            )
        )
    rows.append(record(9, "reply", "ExecutionDataEnd"))
    return rows


def terminal_verdict(frames):
    return race_verdict(MARKERS, ENTRIES, *sampling_replies(frames))


class RaceReplay(unittest.TestCase):
    def test_completed_row_then_empty_history_then_execution(self):
        frames = sample(1, 0, terminal=True) + sample(2, 250) + sample(3, 500, execution=True)
        status, evidence = terminal_verdict(frames)
        self.assertEqual(status, "OBSERVED")
        self.assertIn(f"{REFS[0]} T1 Filled at {stamp(4)}", evidence)
        self.assertIn(
            f"first execution {EXEC} in request 3 at {stamp(508)} (504.000 ms after T1",
            evidence,
        )
        self.assertIn(
            f"request 2 sent at {stamp(250)} ended at {stamp(259)} without a row for the entry",
            evidence,
        )

    def test_partial_fill_then_empty_reply_without_later_execution_is_observed(self):
        frames = sample(1, 0, partial=True) + sample(2, 250)
        status, evidence = terminal_verdict(frames)
        self.assertEqual(status, "OBSERVED")
        self.assertIn(f"{REFS[0]} T1 Cancelled at {stamp(4)}, no matching execution row", evidence)
        self.assertIn(f"ended at {stamp(259)} without a row for the entry", evidence)

    def test_first_post_terminal_answer_must_end_within_500_ms(self):
        cases = (
            (495, "NOT OBSERVED", "every answered post-T1 request contained the entry"),
            (496, "INCONCLUSIVE", "first post-T1 answer exceeded bound"),
        )
        for offset, expected, reason in cases:
            with self.subTest(offset=offset):
                frames = sample(1, 0, terminal=True) + sample(2, offset, execution=True)
                status, evidence = terminal_verdict(frames)
                self.assertEqual(status, expected)
                self.assertIn(reason, evidence)
                self.assertIn(f"{offset + 5}.000 ms after T1, bound 500 ms", evidence)

    def test_missing_execution_end_is_not_an_empty_reply(self):
        frames = sample(1, 0, terminal=True)
        frames += [row for row in sample(2, 250) if row["name"] != "ExecutionDataEnd"]
        status, evidence = terminal_verdict(frames)
        self.assertEqual(status, "INCONCLUSIVE")
        self.assertIn("no answered executions request sent after T1", evidence)
        frames += sample(3, 490, execution=True)
        status, evidence = terminal_verdict(frames)
        self.assertEqual(status, "NOT OBSERVED")
        self.assertIn(f"request 3 sent at {stamp(490)} ended at {stamp(499)}", evidence)

    def test_only_post_terminal_send_can_prove_empty_history(self):
        for sent in (0, 4):
            with self.subTest(sent=sent):
                frames = sample(1, 0, terminal=True)
                frames[0]["time"] = stamp(sent)
                frames += sample(2, 250, execution=True)
                status, evidence = terminal_verdict(frames)
                self.assertEqual(status, "NOT OBSERVED")
                self.assertIn(
                    f"request 2 sent at {stamp(250)} ended at {stamp(259)}",
                    evidence,
                )

    def test_first_execution_from_in_flight_request_does_not_cover_t1(self):
        frames = sample(1, 0, terminal=True, execution=True)
        status, evidence = terminal_verdict(frames)
        self.assertEqual(status, "INCONCLUSIVE")
        self.assertIn(f"4.000 ms after T1, ended at {stamp(9)}", evidence)
        self.assertIn("no answered executions request sent after T1", evidence)

        status, evidence = terminal_verdict(frames + sample(2, 250))
        self.assertEqual(status, "INCONCLUSIVE")
        self.assertIn("request 2", evidence)
        self.assertIn("omitted the previously seen entry", evidence)

    def test_execution_without_a_completed_order_is_inconclusive(self):
        self.assertEqual(
            terminal_verdict(sample(1, 0, execution=True)),
            (
                "INCONCLUSIVE",
                f"{REFS[0]} has an in-cut or undated execution without a terminal row",
            ),
        )

    def test_previous_answer_proves_no_race_despite_timeouts_or_later_empty_answer(
        self,
    ):
        timeout = sample(2, -250)[0]
        frames = (
            sample(1, -500, execution=True)
            + [timeout, frame(1750, "request_timeout", req=2)]
            + sample(3, 0, terminal=True)
            + sample(4, 250)
        )
        status, evidence = terminal_verdict(frames)
        self.assertEqual(status, "NOT OBSERVED")
        self.assertIn("496.000 ms before T1", evidence)
        self.assertIn("request 1 contained the entry and ended by T1", evidence)

    def test_replay_detects_an_inferred_fill_and_race(self):
        trade = "35e5c4de-3799-5acd-b1a3-837fc4d6a3c9"
        with TemporaryDirectory() as path:
            directory = Path(path)
            (directory / "phase.log").write_text(
                "".join(f"{time} {name}\n" for name, time in MARKERS.items())
            )
            (directory / "observer.log").write_text(
                "".join(
                    f"{stamp(0)} ORDER cut-fill-entry submit {ref} {side} 20000 EUR/USD\n"
                    for ref, side in zip(REFS, ("SELL", "BUY", "SELL"), strict=True)
                )
                + f"{stamp(300)} FILL PROBE execution={trade} executed={stamp(0)} "
                f"source=recovery fee=- ref={REFS[0]}\n"
            )
            (directory / "fill-race.jsonl").write_text(
                "".join(
                    json.dumps(row) + "\n"
                    for row in (
                        sample(1, 0, terminal=True)
                        + sample(2, 250)
                        + sample(3, 500, execution=True)
                    )
                )
            )
            race, restore, inferred = replay(directory)
        self.assertEqual(race[:2], ("Terminal row before execution", "OBSERVED"))
        self.assertEqual(
            restore,
            (
                "Restore evidence before 1102",
                "INCONCLUSIVE",
                "no sampler answer paired with 1102, no node execution-socket 1102",
            ),
        )
        self.assertEqual(
            inferred,
            (
                "Node inferred fill",
                "OBSERVED",
                f"{REFS[0]} OBSERVED inferred fill {trade} (observer.log:4)",
            ),
        )

    def test_node_trade_id_matches_venue_history(self):
        observer = f"FILL PROBE execution={EXEC} executed={stamp(0)} source=live fee=2.00 USD ref={REFS[0]}"
        node = f"WIRE EXEC conn=1 rx=2 type=ExecutionData req=1 exec_id={EXEC}"
        self.assertEqual(
            inferred_verdict(ENTRIES, observer, node, []),
            (
                "NOT OBSERVED",
                f"{REFS[0]} NOT OBSERVED no inferred fill, IB execution ID {EXEC}",
            ),
        )

    def test_inferred_verdict_reports_each_entry_from_multiline_log(self):
        sampler_trade = "00001111.00000154.01.01"
        inferred_trade = "synthetic-trade"
        missing_ib_trade = "00001111.00000155.01.02"
        observer = "\n".join(
            [
                f"{stamp(0)} START",
                f"{stamp(1)} FILL PROBE execution={sampler_trade} executed={stamp(0)} "
                f"source=live fee=2.00 USD ref={REFS[0]}",
                f"{stamp(2)} FILL PROBE execution={inferred_trade} executed={stamp(0)} "
                f"source=recovery fee=- ref={REFS[1]}",
                f"{stamp(3)} FILL PROBE execution={missing_ib_trade} executed={stamp(0)} "
                f"source=live fee=2.00 USD ref={REFS[2]}",
                f"{stamp(4)} STOP",
            ]
        )
        node = f"WIRE EXEC conn=1 rx=2 type=CommissionReport exec_id={missing_ib_trade}"
        frames = [{"name": "ExecutionData", "exec_id": sampler_trade}]
        self.assertEqual(
            inferred_verdict(ENTRIES, observer, node, frames),
            (
                "OBSERVED",
                f"{REFS[0]} NOT OBSERVED no inferred fill, IB execution ID {sampler_trade} / "
                f"{REFS[1]} OBSERVED inferred fill {inferred_trade} (observer.log:3) / "
                f"{REFS[2]} INCONCLUSIVE no matching IB execution frame for {missing_ib_trade} (observer.log:4)",
            ),
        )

    def test_node_recovery_and_cash_verdicts_replay_three_distinct_entries(self):
        with TemporaryDirectory() as path:
            directory = Path(path)
            (directory / "phase.log").write_text(
                "".join(f"{time} {name}\n" for name, time in MARKERS.items())
                + f"{stamp(-120000)} FILL_ARM\n"
            )
            log = [f"{stamp(-121000)} START Cut clients data=930 exec=931 check=933"]
            node = [
                f"{stamp(1000)} [INFO] OUTAGE-001.nautilus_interactive_brokers::execution::updates::notices: "
                "Received IB order notice: [1102]"
            ]
            for number, ref in enumerate(REFS, 1):
                trade = f"00001111.00000124.01.0{number}"
                log += [
                    f"{stamp(-120000)} ORDER cut-fill-entry submit {ref} BUY 20000 EUR/USD",
                    f"{stamp(1200)} FILL LISTED execution={trade} quantity=20000 "
                    f"price=1.0838 fee=2 ref={ref}",
                    f"{stamp(1300)} FILL adapter tag=cut-fill-entry execution={trade} fee=Some(Money(2.00, USD))",
                    f"{stamp(1300)} FILL PROBE execution={trade} executed={stamp(-500)} "
                    f"source=recovery price=1.08380 fee=2.00 USD quantity=20000 ref={ref}",
                ]
                node += [
                    f"{stamp(1200)} WIRE EXEC conn=1 rx={2 * number} type=ExecutionData req=10 exec_id={trade} price=1.0838",
                    f"{stamp(1201)} WIRE EXEC conn=1 rx={2 * number + 1} type=CommissionReport exec_id={trade} fee=2.0",
                ]
            (directory / "node.log").write_text("\n".join(node) + "\n")

            def verdicts(observer):
                (directory / "observer.log").write_text("\n".join(observer) + "\n")
                run = subprocess.run(
                    [require_observer(), "--replay-node-log", directory],
                    capture_output=True,
                    check=True,
                    text=True,
                    timeout=5,
                )
                return {
                    question: (status, evidence)
                    for prefix, question, status, evidence in (
                        line.split("\t", 3)
                        for line in run.stdout.splitlines()
                        if line.startswith("VERDICT\t")
                    )
                }

            results = verdicts([*log, f"{stamp(50000)} FILL PROBE EUR cash restored=true"])
            self.assertEqual(results["Order recovered after link restore"][0], "PASS")
            self.assertEqual(results["Fill during cut"][0], "PASS")
            for ref in REFS:
                self.assertIn(
                    f"{ref} PASS Entry fill from recovery",
                    results["Order recovered after link restore"][1],
                )

            usd_log = [
                *log,
                f"{stamp(-121000)} FILL PROBE baseline USD cash=5000.00",
                f"{stamp(50000)} FILL PROBE EUR cash restored=true",
            ]
            for usd in (
                [],
                [
                    f"{stamp(50000)} FILL PROBE ending USD cash=4900.00 change=-100 expected=-5 matched=false"
                ],
            ):
                with self.subTest(usd=usd):
                    self.assertEqual(
                        verdicts([*usd_log, *usd])["Fill during cut"],
                        results["Fill during cut"],
                    )

            results = verdicts(
                [*log, log[-1], f"{stamp(50000)} FILL PROBE EUR cash restored=false"]
            )
            self.assertEqual(results["Order recovered after link restore"][0], "FAIL")
            self.assertIn(
                "Expected one event for 00001111.00000124.01.03, saw 2",
                results["Order recovered after link restore"][1],
            )
            self.assertEqual(
                results["Fill during cut"],
                ("INCONCLUSIVE", "EUR cash restoration was not confirmed"),
            )
