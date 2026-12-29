import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

import run

TABLE = """| Phase | Check | Verdict | Evidence |
| --- | --- | --- | --- |
| short | Orders across cut | {} | evidence |
| short | Leftover orders | {} | observer.log |
"""


class OutageVerdict(unittest.TestCase):
    def test_one_verdict_for_a_table_of_checks(self):
        cases = (
            (TABLE.format("PASS", "none"), "CONFIRMED"),
            (TABLE.format("FAIL", "none"), "REFUTED"),
            (TABLE.format("HELD", "none"), "NOT OBSERVED"),
            (TABLE.format("PASS", "check log"), "NOT OBSERVED"),
            (
                "# Paper TWS outage run\n\nStopped: a failure.\n\n" + TABLE.format("PASS", "none"),
                "NOT OBSERVED",
            ),
        )
        for summary, expected in cases:
            with self.subTest(summary=summary):
                self.assertEqual(run.outage_verdict(summary), expected)

    def test_an_outage_is_seen_only_when_every_outage_phase_had_one(self):
        cases = (
            ({"dry": "", "short": "CUT RESTORE"}, True),
            ({"restart": "PORT_DOWN PORT_UP", "short": "CUT"}, True),
            ({"restart": "RESTART_SKIPPED", "short": "CUT"}, False),
            ({"short": "BARS_CHECK"}, False),
            ({"dry": ""}, False),
        )
        for phases, expected in cases:
            with self.subTest(phases=phases), TemporaryDirectory() as path:
                for phase, marks in phases.items():
                    (Path(path) / phase).mkdir()
                    (Path(path) / phase / "phase.log").write_text(
                        "".join(f"2026-01-01T00:00:00Z {mark}\n" for mark in marks.split())
                    )
                self.assertEqual(run.outage_seen(Path(path)), expected)
