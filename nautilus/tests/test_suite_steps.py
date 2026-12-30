import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from saved_logs import (
    OUTAGE,
    REF,
    TRADE,
    UPDATES,
    require_observer,
    stamp,
    suite_function,
    suite_text,
)


class RestartFillStep(unittest.TestCase):
    def step(self, observer):
        suite = suite_text()
        functions = "".join(
            f"{name}() {{" + suite.split(f"\n{name}() {{", 1)[1].split("\n}\n", 1)[0] + "\n}\n"
            for name in ("restart_fill", "wait_fill_settled")
        )
        with TemporaryDirectory() as path:
            (Path(path) / "observer.log").write_text(observer)
            script = f"""set -euo pipefail
phase_dir=$1
failure=
sleep() {{ SECONDS=$((SECONDS + 30)); }}
observer_alive() {{ return 0; }}
mark() {{ printf 'mark %s\\n' "$1"; }}
{functions}
restart_fill
printf 'failure=%s\\n' "$failure"
"""
            run = subprocess.run(
                ["/bin/bash", "-c", script, "bash", path],
                capture_output=True,
                check=True,
                text=True,
                timeout=10,
            )
        return run.stdout.splitlines()

    def test_restart_goes_ahead_whatever_the_fill_does(self):
        filled = f"{stamp(0)} FILL PROBE execution={TRADE} ref={REF}\n"
        settled = f"{stamp(1)} FILL PROBE settled\n"
        cases = (
            (filled + settled, ["mark FILL_ARM", "failure="]),
            (
                settled,
                [
                    "mark FILL_ARM",
                    "Entry did not fill. Continuing.",
                    "failure=",
                ],
            ),
            (
                f"{stamp(0)} FILL PROBE skipped: open order\n",
                [
                    "mark FILL_ARM",
                    "Fill skipped, see observer.log. Continuing.",
                    "failure=",
                ],
            ),
            (
                filled,
                [
                    "mark FILL_ARM",
                    "Fill or its offset did not finish. Check the paper EUR position. Continuing.",
                    "mark FILL_ABORT",
                    "failure=",
                ],
            ),
        )
        for observer, output in cases:
            with self.subTest(observer=observer):
                self.assertEqual(self.step(observer), output)


class DryStep(unittest.TestCase):
    ACCEPTED = f"{stamp(1)} ORDER resting Accepted Accepted(...)\n"

    def step(self, mode, fill, observer=ACCEPTED, result=1):
        suite = suite_text()
        body = suite.split("\nrun_dry() {", 1)[1].split("\n}\n", 1)[0]
        script = f"""set -euo pipefail
phase_dir=$1
failure=
port=7497
mode={mode}
fill_during_cut={fill}
start_observer() {{ printf 'start %s\\n' "$*"; }}
countdown() {{ printf 'countdown %s\\n' "$1"; }}
wait_resting_accepted() {{ grep -q ' ORDER resting Accepted ' "$phase_dir/observer.log"; }}
restart_fill() {{ echo fill; }}
phase_result() {{ return {result}; }}
name_hold() {{ :; }}
run_dry() {{{body}
}}
run_dry || printf '%s\\n' "$failure"
"""
        with TemporaryDirectory() as path:
            (Path(path) / "observer.log").write_text(observer)
            run = subprocess.run(
                ["/bin/bash", "-c", script, "bash", path],
                capture_output=True,
                check=True,
                text=True,
                timeout=5,
            )
        return run.stdout.splitlines()

    def test_only_the_dry_mode_with_the_option_rehearses_the_fill(self):
        cases = (
            ("dry", 0, ["Expected duration: about 2 minutes.", "start dry observe 90"]),
            (
                "dry",
                1,
                ["Expected duration: about 5 minutes.", "start dry observe 240"],
            ),
            ("all", 1, ["start dry observe 90"]),
        )
        for mode, fill, start in cases:
            with self.subTest(mode=mode, fill=fill):
                duration = start[-1].rsplit(" ", 1)[1]
                expected = [
                    *start,
                    f"Paper preflight is running for about {duration} s.",
                ]
                if mode == "dry" and fill:
                    expected += ["countdown 20", "fill"]
                expected.append("Preflight failed. See dry/observer.log")
                self.assertEqual(self.step(mode, fill), expected)

    def test_no_fill_is_sent_while_the_resting_order_is_not_accepted(self):
        lines = self.step("dry", 1, observer="")
        self.assertEqual(lines[3:], ["countdown 20", "Preflight failed. See dry/observer.log"])

    def test_missing_depth_rows_stop_the_preflight(self):
        passed = (
            f"{stamp(1)} CANCEL shutdown O-1\n"
            f"{stamp(2)} CANCEL shutdown O-2\n"
            "VERDICT\tShutdown cancels\tPASS\tevidence\n"
        )
        stop = (
            "Preflight got no market depth rows for EUR/USD. See the depth notice in dry/node.log"
        )
        for count, expected in ((0, [stop]), (7, [])):
            with self.subTest(count=count):
                observer = f"{passed}{stamp(3)} COUNT book_l2={count}\n"
                lines = self.step("dry", 0, observer=observer, result=0)
                self.assertEqual(lines[3:], expected)

    def test_validation_uses_the_paper_port_whatever_ib_port_says(self):
        require_observer()
        run = subprocess.run(
            [OUTAGE / "suite.sh", "--validate", "dry"],
            env={"PATH": "/usr/bin:/bin", "FILL_DURING_CUT": "1", "IB_PORT": "7496"},
            capture_output=True,
            check=True,
            text=True,
            timeout=5,
        )
        self.assertIn(" port=7497 ", run.stdout)


class Hold(unittest.TestCase):
    PENDING = (
        f"{stamp(10)} [DEBUG] OUTAGE-001.{UPDATES} Order status update for order {REF}: ApiPending"
    )

    def failure(self, observer, node):
        suite = suite_text()
        body = suite.split("\nname_hold() {", 1)[1].split("\n}\n", 1)[0]
        with TemporaryDirectory() as path:
            (Path(path) / "observer.log").write_text(observer)
            (Path(path) / "node.log").write_text(node)
            script = f"""set -euo pipefail
phase_dir=$1
failure=generic
name_hold() {{{body}
}}
name_hold
printf '%s\\n' "$failure"
"""
            run = subprocess.run(
                ["/bin/bash", "-c", script, "bash", path],
                capture_output=True,
                check=True,
                text=True,
                timeout=5,
            )
        return run.stdout.strip()

    def test_names_the_hold_only_for_an_order_that_never_worked(self):
        accepted = f"{stamp(11)} ORDER resting Accepted Accepted(...)\n"
        held = (
            "TWS holds API orders in ApiPending, so none of them works. Answer the "
            "dialog or warning on the TWS screen, then rerun"
        )
        for observer, node, expected in (
            ("", self.PENDING, held),
            (accepted, self.PENDING, "generic"),
            ("", "", "generic"),
        ):
            with self.subTest(observer=observer, node=node):
                self.assertEqual(self.failure(observer, node), expected)


class RestartStep(unittest.TestCase):
    def step(self, reopen_after, answers_after=0):
        suite = suite_text()
        waits = "\n".join(
            row for row in suite.splitlines() if row.startswith(("reopen_", "session_"))
        )
        # Each sleep of the step passes 30 s, the port closes at the first probe, and an API
        # session answers some time after the port reopens
        script = f"""set -euo pipefail
{waits}
phase_dir=$1 failure= closed_at=
port=7497 mode=restart-short fill_during_cut=1 restart_confirmed=1 warmup=0
start_observer() {{ printf 'start %s\\n' "$*"; }}
countdown() {{ printf 'countdown %s\\n' "$2"; }}
observer_alive() {{ :; }}
restart_fill() {{ :; }}
mark() {{ printf 'mark %s\\n' "$1"; }}
phase_result() {{ printf 'result %s\\n' "$*"; }}
sleep() {{
    SECONDS=$((SECONDS + 30))
    if [[ -n $closed_at ]] && (( SECONDS - closed_at >= {reopen_after + answers_after} )); then
        echo 'Successfully reconnected to TWS/Gateway' >> "$phase_dir/node.log"
    fi
}}
nc() {{
    if [[ -z $closed_at ]]; then closed_at=$SECONDS; return 1; fi
    (( SECONDS - closed_at >= {reopen_after} ))
}}
{suite_function("run_restart")}
run_restart || printf 'failure %s\\n' "$failure"
"""
        with TemporaryDirectory() as path:
            (Path(path) / "observer.log").write_text(
                "READY resting order accepted and streams active\nHISTORY BARS complete\n"
            )
            (Path(path) / "node.log").write_text("")
            run = subprocess.run(
                ["/bin/bash", "-c", script, "bash", path],
                capture_output=True,
                check=True,
                text=True,
                timeout=10,
            )
        return run.stdout

    def test_a_late_port_is_named_and_the_restart_goes_on(self):
        output = self.step(reopen_after=200)
        self.assertIn("start restart verify-restart 2040\n", output)
        self.assertEqual(output.count("Port 7497 is still closed"), 2)
        self.assertIn("IBKR Trader Workstation", output)
        self.assertIn("mark PORT_UP\n", output)
        self.assertTrue(output.endswith("result stop\n"), output)

    def test_a_port_that_stays_closed_stops_the_run(self):
        output = self.step(reopen_after=10**6)
        self.assertIn(
            "failure TWS port 7497 stayed closed for 10 minutes after the restart\n",
            output,
        )
        self.assertNotIn("mark PORT_UP", output)
        self.assertNotIn("result", output)

    def test_the_recording_waits_for_a_session_that_answers(self):
        output = self.step(reopen_after=0, answers_after=90)
        self.assertIn(
            "mark PORT_UP\nTWS port reopened. Waiting for an API session to answer.\n",
            output,
        )
        self.assertEqual(output.count("No API session has answered"), 1)
        self.assertIn(
            "TWS answers. Recording for 10 minutes.\ncountdown Restart recording ends\n",
            output,
        )
        self.assertTrue(output.endswith("result stop\n"), output)

    def test_an_open_port_that_answers_no_session_stops_the_run(self):
        output = self.step(reopen_after=0, answers_after=10**6)
        self.assertIn(
            "failure TWS port 7497 is open, but no API session answered for 3 minutes\n",
            output,
        )
        self.assertNotIn("Restart recording ends", output)
        self.assertNotIn("result", output)


class StopRow(unittest.TestCase):
    ORDER = "O-20260101-000000-001-000-11"

    def summary(self, last_phase):
        script = f"""set -euo pipefail
mode=restart-short port=7497 fill_during_cut=0 fill_race=0 last_phase={last_phase}
failure='short observer reported an incomplete phase'
run_dir=$1 phases=(short)
redact() {{ cat; }}
{suite_function("left_to_do")}
{suite_function("stopped_incomplete")}
{suite_function("stop_row")}
{suite_function("summary")}
summary
"""
        with TemporaryDirectory() as path:
            phase = Path(path) / "short"
            phase.mkdir()
            (phase / "phase.log").write_text("")
            (phase / "node.log").write_text(
                f"{stamp(1)} [INFO] node: stopping\n"
                f'Submission recovery incomplete at shutdown: unresolved ["{self.ORDER}"]\n'
            )
            (phase / "observer.log").write_text(
                f"VERDICT\tShutdown cancels\tINCONCLUSIVE\t{self.ORDER} unobserved\n"
                f"VERDICT\tOrders across cut\tHELD\t{self.ORDER} held by TWS\n"
                f"{stamp(9)} LEFTOVER none: 0 orders from this phase open at TWS\n"
            )
            run = subprocess.run(
                ["/bin/bash", "-c", script, "bash", path],
                capture_output=True,
                check=True,
                text=True,
                timeout=10,
            )
        rows = run.stdout.splitlines()
        return (
            [row for row in rows if row.startswith("Stopped:")],
            [row for row in rows if "| Why the run stopped |" in row],
        )

    def test_names_the_check_behind_the_stop_and_what_was_recorded(self):
        reason = f'Submission recovery incomplete at shutdown: unresolved ["{self.ORDER}"]'
        cases = (
            ("short", " All planned phases were recorded.", "All planned phases were recorded."),
            ("long", "", "Later phases did not run."),
        )
        for last_phase, header, recorded in cases:
            with self.subTest(last_phase=last_phase):
                stopped, row = self.summary(last_phase)
                self.assertEqual(
                    stopped, [f"Stopped: short observer reported an incomplete phase.{header}"]
                )
                self.assertEqual(
                    row,
                    [
                        "| short | Why the run stopped | HELD | Caused by the check Orders across "
                        f"cut. {recorded} The observer ended with: {reason} |"
                    ],
                )


class LeftToDo(unittest.TestCase):
    def summary(self, observer):
        script = f"""set -euo pipefail
mode=restart-short port=7497 fill_during_cut=1 fill_race=0 failure=
run_dir=$1 phases=(restart)
redact() {{ cat; }}
{suite_function("left_to_do")}
{suite_function("summary")}
summary
"""
        with TemporaryDirectory() as path:
            phase = Path(path) / "restart"
            phase.mkdir()
            (phase / "phase.log").write_text(f"{stamp(1)} FILL_ARM\n")
            (phase / "observer.log").write_text(
                f"{stamp(0)} FILL PROBE baseline EUR cash=-100.00\n{observer}"
            )
            run = subprocess.run(
                ["/bin/bash", "-c", script, "bash", path],
                capture_output=True,
                check=True,
                text=True,
                timeout=10,
            )
        return [row for row in run.stdout.splitlines() if row.startswith("Left to do:")]

    def test_unconfirmed_orders_and_cash_are_left_to_the_user(self):
        rows = self.summary(f"{stamp(9)} LEFTOVER check failed: connection refused\n")
        self.assertEqual(
            rows,
            [
                (
                    "Left to do: the restart phase did not confirm that its orders are "
                    "cancelled. When TWS answers on port 7497, cancel each working "
                    "EUR/USD order in its Orders tab."
                ),
                (
                    "Left to do: the restart phase did not confirm its EUR cash. It was "
                    "-100.00 before the fill: compare the cash and the EUR.USD position "
                    "in TWS."
                ),
            ],
        )

    def test_a_confirmed_phase_leaves_nothing(self):
        rows = self.summary(
            f"{stamp(8)} FILL PROBE EUR cash restored=true\n"
            f"{stamp(9)} LEFTOVER none: 0 orders from this phase open at TWS\n"
        )
        self.assertEqual(rows, [])
