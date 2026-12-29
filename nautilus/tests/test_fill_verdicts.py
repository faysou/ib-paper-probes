import unittest

from saved_logs import (
    ENTRY,
    EXIT,
    REF,
    SOLD,
    TRADE,
    cut_fill,
    duplicate_dropped,
    listed,
    node_frames,
    published,
    replay,
    stamp,
)


class Fills(unittest.TestCase):
    def results(self, price, adapter_events=1, node=()):
        fill = published(130, TRADE, 20000, price, "2.00")
        return cut_fill(
            fill * adapter_events + [listed(190, TRADE, 20000, 1.0838, 2)],
            [*node_frames(TRADE, 1.0838, 2.0), *node],
        )

    def test_entry_price_must_match_the_execution_frame(self):
        for price, expected in (("1.08380", "PASS"), ("1.08390", "FAIL")):
            with self.subTest(price=price):
                status, evidence = self.results(price)["Order recovered after link restore"]
                self.assertEqual(status, expected)
                self.assertIn(f"price {price}", evidence)

    def test_fill_published_twice_fails(self):
        for events, node, expected in (
            (1, [], "PASS"),
            (2, [], "FAIL"),
            (1, [duplicate_dropped(131)], "FAIL"),
        ):
            with self.subTest(events=events, node=node):
                results = self.results("1.08380", events, node)
                self.assertEqual(results["Fill commission sequence"][0], expected)


SPLIT = (
    ("00001111.00000124.01.01", 12000, "1.08380", "1.20", 1.0838, 1.2),
    ("00001111.00000124.02.01", 8000, "1.08390", "0.80", 1.0839, 0.8),
)


class SplitFills(unittest.TestCase):
    def results(self, publications, listing=SPLIT):
        observer = []
        node = []
        for trade, quantity, price, fee, traded, charged in publications:
            observer += published(130, trade, quantity, price, fee)
            node += node_frames(trade, traded, charged)
        for trade, quantity, _, _, traded, charged in listing:
            observer.append(listed(190, trade, quantity, traded, charged))
        return cut_fill(observer, node)["Order recovered after link restore"]

    def test_each_execution_published_once_passes(self):
        status, evidence = self.results(SPLIT)
        self.assertEqual(status, "PASS")
        self.assertIn(f"2 executions of {REF} published once each, quantity 20000", evidence)

    def test_duplicate_within_a_split_fails(self):
        status, evidence = self.results((*SPLIT, SPLIT[1]))
        self.assertEqual(status, "FAIL")
        self.assertIn(f"Expected one event for {SPLIT[1][0]}, saw 2", evidence)

    def test_missing_or_different_execution_fails(self):
        first, second = SPLIT
        cases = (
            ((first,), f"TWS execution {second[0]} was not published"),
            (
                (first, (second[0], 7000, *second[2:])),
                f"execution {second[0]} quantity differs",
            ),
        )
        for publications, problem in cases:
            with self.subTest(problem=problem):
                status, evidence = self.results(publications)
                self.assertEqual(status, "FAIL")
                self.assertIn(problem, evidence)

    def test_fill_the_adapter_never_published_fails(self):
        trade, quantity, _, _, price, fee = SPLIT[0]
        observer = [
            f"{stamp(190)} FILL PROBE TWS execution={trade} executed={stamp(60)} ref={REF}",
            listed(190, trade, quantity, price, fee),
        ]
        status, evidence = cut_fill(observer, [])["Order recovered after link restore"]
        self.assertEqual(status, "FAIL")
        self.assertIn(f"TWS execution {trade} was not published", evidence)

    def test_without_the_tws_listing_the_set_is_unconfirmed(self):
        self.assertEqual(self.results(SPLIT, listing=())[0], "INCONCLUSIVE")


class RestartFills(unittest.TestCase):
    MARKS = ((-120, "FILL_ARM"), (0, "PORT_DOWN"), (10, "PORT_UP"))

    def observer(self, settled=-100):
        orders = [
            f"{stamp(-119)} ORDER cut-fill-entry submit {ENTRY} BUY 20000",
            f"{stamp(-117)} ORDER cut-fill-exit submit {EXIT} SELL 20000",
        ]
        return [
            *orders,
            *published(-118, TRADE, 20000, "1.08380", "2.00", ENTRY),
            *published(-116, SOLD, 20000, "1.08370", "2.00", EXIT, "OFFSET"),
            listed(-101, TRADE, 20000, 1.0838, 2, ENTRY),
            listed(-101, SOLD, 20000, 1.0837, 2, EXIT),
            f"{stamp(settled)} FILL PROBE settled",
        ]

    def verdict(self, observer, node=(), marks=MARKS):
        return replay("Restart", marks, observer, node)["Fills across restart"]

    def test_entry_and_offset_published_once_pass(self):
        status, evidence = self.verdict(self.observer())
        self.assertEqual(status, "PASS")
        for ref in (ENTRY, EXIT):
            self.assertIn(f"1 executions of {ref} published once each, quantity 20000", evidence)

    def test_publication_after_the_restart_fails(self):
        again = published(20, TRADE, 20000, "1.08380", "2.00", ENTRY)
        inferred = published(20, "INFERRED-1", 20000, "1.08380", "0", ENTRY)
        cases = (
            (again, [], f"Expected one event for {TRADE}, saw 2"),
            (inferred, [], "TWS does not list execution INFERRED-1"),
            ([], [duplicate_dropped(20)], "duplicate fill node.log:1"),
        )
        for rows, node, problem in cases:
            with self.subTest(problem=problem):
                status, evidence = self.verdict(self.observer() + rows, node)
                self.assertEqual(status, "FAIL")
                self.assertIn(problem, evidence)

    def test_unfinished_probe_is_not_observed(self):
        unfilled = [
            f"{stamp(-119)} ORDER cut-fill-entry submit {ENTRY} BUY 20000",
            f"{stamp(-118)} FILL PROBE settled",
        ]
        cases = (
            (unfilled, self.MARKS, "The entry did not fill"),
            (self.observer(settled=20), self.MARKS, "did not finish in time"),
            (self.observer(), self.MARKS[:1], "No API restart was recorded"),
            (
                [f"{stamp(-150)} FILL PROBE skipped: open order"],
                self.MARKS,
                "did not finish in time",
            ),
        )
        for observer, marks, reason in cases:
            with self.subTest(reason=reason):
                status, evidence = self.verdict(observer, marks=marks)
                self.assertEqual(status, "NOT OBSERVED")
                self.assertIn(reason, evidence)


class Rehearsal(unittest.TestCase):
    def verdict(self, observer):
        results = replay("Dry", ((-120, "FILL_ARM"),), observer, [])
        self.assertNotIn("Fills across restart", results)
        return results["Restart fill rehearsal"]

    def test_fill_listing_and_cash_without_a_restart(self):
        filled = RestartFills().observer()
        restored = f"{stamp(60)} FILL PROBE EUR cash restored=true"
        cases = (
            ([*filled, restored], "PASS", "published once each"),
            (
                [*filled, f"{stamp(60)} FILL PROBE EUR cash restored=false"],
                "FAIL",
                "restored=false",
            ),
            (filled, "INCONCLUSIVE", "EUR cash was not checked"),
            (
                [row for row in filled if "LISTED" not in row] + [restored],
                "INCONCLUSIVE",
                "TWS listed no execution",
            ),
            (
                [row for row in filled if "settled" not in row] + [restored],
                "NOT OBSERVED",
                "did not finish in time",
            ),
        )
        for observer, expected, reason in cases:
            with self.subTest(reason=reason):
                status, evidence = self.verdict(observer)
                self.assertEqual(status, expected)
                self.assertIn(reason, evidence)
