import unittest

from saved_logs import (
    CUT,
    CUT_MARKS,
    LATE,
    LATER,
    UPDATES,
    bar,
    history,
    replay,
    stamp,
    warning,
)


class MinuteBars(unittest.TestCase):
    def verdict(self, observer, node=()):
        return replay("Cut", CUT_MARKS, observer, node)["Minute bars after outage"]

    def test_published_once_and_equal_to_the_download(self):
        published = [bar(-59, -60), bar(1, 0), bar(130, 60), bar(131, 120)]
        status, evidence = self.verdict(published + history(-60, 0, 60, 120))
        self.assertEqual(status, "PASS")
        self.assertIn("4 closes equal the download", evidence)

    def test_each_correction_needs_its_own_warning(self):
        published = [
            bar(-59, -60),
            bar(10, 0),
            bar(130, 0, LATE),
            bar(140, 0, LATER),
            bar(141, 60),
            bar(142, 120),
        ]
        download = history(-60, 0, 60, 120, values={0: LATER})
        warnings = [warning(129, 0), warning(139, 0)]
        status, evidence = self.verdict(published + download, warnings)
        self.assertEqual(status, "PASS")
        self.assertIn("2 allowed corrections", evidence)
        status, evidence = self.verdict(published + download, warnings[:1])
        self.assertEqual(status, "FAIL")
        self.assertIn("1 duplicates", evidence)

    def test_differences_from_the_download_fail(self):
        published = [bar(-59, -60), bar(1, 0), bar(130, 60), bar(131, 120)]
        cases = (
            (
                history(-60, 0, 60, 120, values={60: LATE}),
                f"close={CUT + 60} published",
            ),
            (history(-60, 0, 120), f"close={CUT + 60} not in the download"),
            (history(-60, 0, 60, 120, 180), f"close={CUT + 180} never published"),
        )
        for download, difference in cases:
            with self.subTest(difference=difference):
                status, evidence = self.verdict(published + download)
                self.assertEqual(status, "FAIL")
                self.assertIn(difference, evidence)

    def test_missing_or_short_download_does_not_pass(self):
        published = [bar(-59, -60), bar(1, 0), bar(130, 60), bar(131, 120)]
        cases = (
            ([], "NOT OBSERVED"),
            ([f"{stamp(400)} HISTORY BARS failed timed out"], "INCONCLUSIVE"),
            (history(-60, 0), "INCONCLUSIVE"),
            (history(60, 120), "INCONCLUSIVE"),
        )
        for download, expected in cases:
            with self.subTest(download=download):
                self.assertEqual(self.verdict(published + download)[0], expected)


class Restart(unittest.TestCase):
    def test_recovery_of_the_closed_socket_must_not_complete_after_the_restart(self):
        marks = ((0, "PORT_DOWN"), (10, "PORT_UP"))

        def recovering(at):
            return (
                f"{stamp(at)} [INFO] OUTAGE-001.{UPDATES} IB order updates were missed; "
                "recovering 1 active orders from IB open orders"
            )

        def done(at):
            return f"{stamp(at)} [INFO] OUTAGE-001.{UPDATES} IB order recovery done: 0"

        for node, stale in (
            ([recovering(-5), done(-4), recovering(11), done(12)], "none"),
            ([recovering(-5), done(12)], "node.log:2"),
        ):
            with self.subTest(stale=stale):
                results = replay("Restart", marks, [], node)
                self.assertIn(
                    f"old socket recovery {stale};",
                    results["API socket restart"][1],
                )


class BarRehearsal(unittest.TestCase):
    def test_closes_both_published_and_downloaded_must_match(self):
        cases = (
            ([bar(1, 0), *history(-60, 0)], "PASS", "1 published closes equal"),
            (
                [bar(1, 0), *history(0, values={0: LATE})],
                "FAIL",
                f"close={CUT} published",
            ),
            ([bar(1, 60), *history(-60, 0)], "NOT OBSERVED", "0 published closes"),
        )
        for observer, expected, evidence in cases:
            with self.subTest(evidence=evidence):
                status, detail = replay("Dry", (), observer, [])["Minute bar rehearsal"]
                self.assertEqual(status, expected)
                self.assertIn(evidence, detail)

    def test_only_a_dry_run_rehearses(self):
        results = replay("Cut", CUT_MARKS, [bar(1, 0), *history(0)], [])
        self.assertNotIn("Minute bar rehearsal", results)
