import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from saved_logs import OUTAGE, suite_text


class SuiteArguments(unittest.TestCase):
    def test_summary_reports_restore_timing(self):
        suite = suite_text()
        summary = suite.split("\nsummary() {", 1)[1].split("\n}\n", 1)[0]
        with TemporaryDirectory() as temp:
            phase = Path(temp) / "short"
            phase.mkdir()
            (phase / "observer.log").write_text(
                "VERDICT\tRestore evidence before 1102\tINFO\tAnswer 1.848 s before sampler 1102\n"
            )
            subprocess.run(
                [
                    "/bin/bash",
                    "-c",
                    f"""
                run_dir=$1
                port=7497
                phases=(short)
                fill_during_cut=1
                fill_race=1
                redact() {{ cat; }}
                summary() {{{summary}
                }}
                summary
                """,
                    "offline-summary",
                    temp,
                ],
                capture_output=True,
                check=True,
                text=True,
                timeout=5,
            )
            report = (Path(temp) / "summary.md").read_text().splitlines()
            self.assertIn(
                "| short | Restore evidence before 1102 | INFO | Answer 1.848 s before sampler 1102 |",
                report,
            )

    def test_fill_race_arms_before_history_and_waits_for_sampling_before_unwind(self):
        suite = suite_text()
        run_cut = suite.split("\nrun_cut() {", 1)[1].split("\n}\n", 1)[0]
        with TemporaryDirectory() as temp:
            result = subprocess.run(
                [
                    "/bin/bash",
                    "-c",
                    f"""
                phase_dir=$1
                wifi=auto
                cut_confirmed=1
                fill_race=1
                fill_during_cut=1
                warmup=0
                history_arm_secs=0
                history_tail_secs=0
                export PATH=/usr/bin:/bin
                grep() {{
                    case "${{!#}}" in
                        */observer.log) return 0 ;;
                        */fill-race.jsonl) test -e "$phase_dir/sampling-ended" ;;
                        *) /usr/bin/grep "$@" ;;
                    esac
                }}
                start_observer() {{ :; }}
                countdown() {{ :; }}
                arm_fill_probe() {{ echo fill; }}
                arm_tick_probe() {{ echo ticks; }}
                fill_ready_for_cut() {{ echo ready; }}
                wifi_power() {{ echo "wifi $1"; }}
                networksetup() {{ echo ': On'; }}
                internet_up() {{ :; }}
                observer_alive() {{ :; }}
                mark() {{ echo "$1"; }}
                uv() {{ echo '1970-01-01T00:00:00Z RESTORE_START'; }}
                sleep() {{
                    echo 'sampling ended'
                    touch "$phase_dir/sampling-ended"
                }}
                wait_cut_observations() {{ :; }}
                wait_fill_settled() {{ echo settled; }}
                phase_result() {{ :; }}
                run_cut() {{{run_cut}
                }}
                run_cut short 120 180
                """,
                    "offline-cut-ordering",
                    temp,
                ],
                capture_output=True,
                check=True,
                text=True,
                timeout=5,
            )
        self.assertEqual(
            result.stdout.splitlines(),
            [
                "fill",
                "ticks",
                "ready",
                "wifi off",
                "CUT",
                "wifi on",
                "RESTORE",
                "sampling ended",
                "FILL_RACE_UNWIND",
                "settled",
            ],
        )

    def test_validation(self):
        cases = (
            (
                {"FILL_RACE": "1"},
                ["short"],
                0,
                "fill_race=1 entry_orders=3 executions_client=935 completed_orders_client=936",
            ),
            (
                {"FILL_RACE": "1", "FILL_DURING_CUT": "0"},
                ["long"],
                0,
                "fill_during_cut=1",
            ),
            ({"FILL_RACE": "1"}, ["long20"], 0, "operator_cut=1"),
            ({"FILL_RACE": "0"}, ["dry"], 0, "operator_cut=0"),
            ({"FILL_DURING_CUT": "1"}, ["short"], 0, "fill_during_cut=1"),
            (
                {"FILL_RACE": "1", "FILL_DURING_CUT": "2"},
                ["short"],
                2,
                "FILL_DURING_CUT must be 0 or 1.",
            ),
            ({"FILL_RACE": "yes"}, ["short"], 2, "FILL_RACE must be 0 or 1."),
            ({"FILL_RACE": "1"}, [], 2, "FILL_RACE=1 requires one real paper TWS cut"),
            (
                {"FILL_RACE": "1"},
                ["dry"],
                2,
                "FILL_RACE=1 requires one real paper TWS cut",
            ),
            (
                {"FILL_RACE": "1", "WIFI": "echo"},
                ["short"],
                2,
                "FILL_RACE=1 requires one real paper TWS cut",
            ),
            ({"FILL_RACE": "1"}, ["short", "long"], 2, "Use one mode"),
        )
        for environment, args, status, message in cases:
            with self.subTest(environment=environment, args=args):
                result = subprocess.run(
                    [OUTAGE / "suite.sh", "--validate", *args],
                    env={
                        "PATH": "/usr/bin:/bin:" + str(Path.home() / ".local/bin"),
                        **environment,
                    },
                    capture_output=True,
                    text=True,
                    timeout=5,
                )
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                self.assertIn(message, result.stdout + result.stderr)

    def test_preflight_checks_the_account_before_it_connects(self):
        result = subprocess.run(
            [OUTAGE / "suite.sh", "--preflight", "dry"],
            env={"PATH": "/usr/bin:/bin"},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=5,
        )

        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("Set TWS_ACCOUNT", result.stderr)
