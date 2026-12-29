import unittest

from saved_logs import (
    AFTER,
    BEFORE,
    CUT_MARKS,
    ENTRY,
    EXIT,
    REF,
    RESTART_MARKS,
    SOLD,
    TRADE,
    cash,
    equity,
    filled,
    ledger,
    listed,
    published,
    read_both,
    reconnected,
    replay,
    restored_link,
    stamp,
)


class CashAfterOutage(unittest.TestCase):
    def restart(self, observer, node=()):
        node = node or [reconnected(20)]
        return replay("Restart", RESTART_MARKS, observer, node)["Cash per currency"]

    def cut(self, observer):
        node = [restored_link(125)]
        return replay("Cut", CUT_MARKS, observer, node)["Cash per currency"]

    def test_a_current_state_after_the_reconnect_passes(self):
        # The ledger carries more decimals than the published balances
        observer = [
            *read_both(-100, BEFORE),
            ledger(23, "EUR:-100.00,USD:49999.9961"),
            cash(23, BEFORE),
        ]
        status, evidence = self.restart(observer)
        self.assertEqual(status, "PASS")
        self.assertIn("first state 3.0s after the reconnect", evidence)

    def test_wrong_or_incomplete_cash_after_a_restart_fails(self):
        current = "EUR:-100.00,USD:49876.03"
        cases = (
            (
                [ledger(23, current), cash(23, BEFORE)],
                "is the first state after the restart and differs from IB's ledger",
            ),
            (
                [*read_both(15, BEFORE), *read_both(23, BEFORE)],
                "published while the API connection was down",
            ),
            ([ledger(23, BEFORE)], "No account state after the reconnect"),
            (
                [ledger(23, BEFORE), cash(23, BEFORE, complete="false")],
                "not a complete state",
            ),
            (
                [ledger(23, BEFORE), cash(23, BEFORE, reports="false")],
                "not a complete state",
            ),
            (read_both(23, "USD:50000.00"), "lacks EUR"),
        )
        for rows, problem in cases:
            with self.subTest(problem=problem):
                status, evidence = self.restart([*read_both(-100, BEFORE), *rows])
                self.assertEqual(status, "FAIL")
                self.assertIn(problem, evidence)

    def test_states_that_tws_cannot_know_better_pass(self):
        # A fill at IB during the cut reaches the TWS ledger after the link is back
        observer = [
            *read_both(-100, BEFORE),
            filled(30),
            *read_both(90, BEFORE),
            ledger(128, BEFORE),
            ledger(131, AFTER),
            cash(140, AFTER),
            ledger(400, AFTER),
        ]
        status, evidence = self.cut(observer)
        self.assertEqual(status, "PASS")
        self.assertIn("3 states, 1 during the outage, 0 without", evidence)
        self.assertIn("275s recorded after it", evidence)

    def test_old_cash_passes_only_until_an_update_is_due(self):
        for published_at, expected in ((230, "PASS"), (320, "FAIL")):
            with self.subTest(published_at=published_at):
                observer = [
                    *read_both(-100, BEFORE),
                    filled(30),
                    ledger(128, BEFORE),
                    ledger(131, AFTER),
                    ledger(published_at - 3, AFTER),
                    cash(published_at, BEFORE),
                    cash(340, AFTER),
                    ledger(400, AFTER),
                ]
                status, evidence = self.cut(observer)
                self.assertEqual(status, expected)
                self.assertEqual(
                    "had replaced more than 180s before" in evidence,
                    expected == "FAIL",
                )

    def test_only_the_cash_between_two_fills_may_miss_the_ledger(self):
        # Bought then sold a second apart: IB sends one ledger update for both
        final = "EUR:-100.00,USD:49998.00"
        bought = "EUR:19900.00,USD:27998.00"
        cases = (
            (bought, 32, "PASS"),
            ("EUR:19900.00,USD:27000.00", 32, "FAIL"),
            ("EUR:39900.00,USD:5996.00", 32, "FAIL"),
            ("EUR:-20100.00,USD:72000.00", 32, "FAIL"),
            (bought, 220, "FAIL"),
        )
        for between, at, expected in cases:
            with self.subTest(between=between, at=at):
                observer = [
                    *read_both(-100, BEFORE),
                    ledger(29, BEFORE),
                    f"{stamp(31)} FILL PROBE execution=B executed={stamp(30)} ref={REF}",
                    f"{stamp(32)} FILL OFFSET execution=S executed={stamp(31)} ref={REF}",
                    listed(32, "B", "20000", "1.1", "2"),
                    listed(32, "S", "20000", "1.1001", "2", side="SELL"),
                    cash(at, between),
                    ledger(at + 1, final),
                    cash(at + 2, final),
                    ledger(400, final),
                ]
                status, evidence = replay("Dry", (), observer, [])["Cash per currency"]
                self.assertEqual(status, expected, evidence)
                self.assertEqual("between two fills" in evidence, expected == "PASS")

    def test_cash_that_no_ledger_read_held_fails(self):
        observer = [
            *read_both(-100, BEFORE),
            ledger(60, BEFORE),
            cash(60, "EUR:-100.00,USD:1.00"),
            *read_both(140, BEFORE),
        ]
        status, evidence = self.cut(observer)
        self.assertEqual(status, "FAIL")
        self.assertIn("differs from every reading of IB's ledger around it", evidence)

    def test_the_last_state_must_end_on_the_ledger(self):
        observer = [
            *read_both(-100, BEFORE),
            filled(30),
            ledger(128, BEFORE),
            cash(130, BEFORE),
            ledger(131, AFTER),
        ]
        cases = (
            (200, "NOT OBSERVED", "no update carried the new ledger in the 69s"),
            (320, "FAIL", "differs from IB's ledger 189s after it moved"),
        )
        for end, expected, reason in cases:
            with self.subTest(end=end):
                status, evidence = self.cut([*observer, ledger(end, AFTER)])
                self.assertEqual(status, expected)
                self.assertIn(reason, evidence)

    def test_without_an_update_or_a_fill_in_the_ledger_it_is_not_observed(self):
        cases = (
            (
                [*read_both(-100, BEFORE), ledger(130, BEFORE)],
                "No account state came after the link was back",
            ),
            (
                [*read_both(-100, BEFORE), filled(30), *read_both(130, BEFORE)],
                "IB's ledger never showed the fill",
            ),
        )
        for observer, reason in cases:
            with self.subTest(reason=reason):
                status, evidence = self.cut(observer)
                self.assertEqual(status, "NOT OBSERVED")
                self.assertIn(reason, evidence)

    def test_without_a_ledger_read_the_verdict_stays_open(self):
        cases = (
            (
                [*read_both(-100, BEFORE), cash(200, BEFORE)],
                "1 without a ledger read",
            ),
            ([cash(-100, BEFORE)], "IB's ledger was never read"),
        )
        for observer, reason in cases:
            with self.subTest(reason=reason):
                status, evidence = self.cut(observer)
                self.assertEqual(status, "INCONCLUSIVE")
                self.assertIn(reason, evidence)

    def test_a_dry_run_compares_every_state(self):
        for published_cash, expected in ((BEFORE, "PASS"), (AFTER, "FAIL")):
            with self.subTest(expected=expected):
                observer = [ledger(-100, BEFORE), cash(-100, published_cash)]
                results = replay("Dry", (), observer, [])
                self.assertEqual(results["Cash per currency"][0], expected)
                self.assertNotIn("Equity across restart", results)


class EquityAcrossRestart(unittest.TestCase):
    def verdict(self, after):
        observer = [
            equity(-5, BEFORE, "EUR:-100.00,USD:50020.00"),
            cash(23, AFTER),
            after,
        ]
        results = replay("Restart", RESTART_MARKS, observer, [reconnected(20)])
        return results["Equity across restart"]

    def priced(self, total_after):
        observer = [
            equity(-5, BEFORE, "EUR:-100.00,USD:150000.00", unpriced=""),
            cash(23, AFTER),
            equity(300, AFTER, total_after, unpriced=""),
        ]
        results = replay("Restart", RESTART_MARKS, observer, [reconnected(20)])
        return results["Equity across restart"]

    def test_equity_that_moves_with_cash_only_passes(self):
        status, evidence = self.verdict(equity(300, AFTER, "EUR:-100.00,USD:50014.00"))
        self.assertEqual(status, "PASS")
        self.assertIn("USD:50020.00 then EUR:-100.00,USD:50014.00", evidence)

    def test_a_priced_holding_may_move_with_its_price(self):
        status, evidence = self.priced("EUR:-100.00,USD:151000.00")
        self.assertEqual(status, "PASS")
        self.assertIn("USD holdings moved 1006.00 with prices", evidence)

    def test_a_holding_counted_twice_fails(self):
        status, evidence = self.priced("EUR:-100.00,USD:249974.00")
        self.assertEqual(status, "FAIL")
        self.assertIn("USD equity moved 99980.00 more than its cash", evidence)

    def test_a_holding_that_gains_a_price_stays_open(self):
        status, evidence = self.verdict(
            equity(300, AFTER, "EUR:-100.00,USD:151000.00", unpriced="")
        )
        self.assertEqual(status, "INCONCLUSIVE")
        self.assertIn("the unpriced instruments changed", evidence)

    def test_a_different_equity_or_position_fails(self):
        cases = (
            (
                equity(300, AFTER, "EUR:-100.00,USD:50020.00"),
                "USD equity moved 6.00 more than its cash",
            ),
            (
                equity(
                    300,
                    AFTER,
                    "EUR:-100.00,USD:50014.00",
                    positions="AAPL.NASDAQ:20:USD",
                ),
                "position AAPL.NASDAQ was 10 and is 20",
            ),
            (
                equity(300, AFTER, "USD:50014.00"),
                "equity reports different currencies",
            ),
        )
        for after, problem in cases:
            with self.subTest(problem=problem):
                status, evidence = self.verdict(after)
                self.assertEqual(status, "FAIL")
                self.assertIn(problem, evidence)


class CashAndPosition(unittest.TestCase):
    def verdict(self, final=AFTER, positions="", listing_fee=2, recorded=300):
        flat = equity(-130, BEFORE, "USD:0", positions="", unpriced="")
        observer = [
            cash(-130, BEFORE),
            flat,
            f"{stamp(-119)} ORDER cut-fill-entry submit {ENTRY} BUY 20000",
            *published(-118, TRADE, 20000, "1.08380", "2.00", ENTRY),
            *published(-116, SOLD, 20000, "1.08370", "2.00", EXIT, "OFFSET"),
            listed(-101, TRADE, 20000, 1.0838, listing_fee, ENTRY),
            listed(-101, SOLD, 20000, 1.0837, 2, EXIT, "SELL"),
            cash(100, final),
            equity(recorded, final, "USD:0", positions=positions, unpriced=""),
        ]
        marks = ((-120, "FILL_ARM"), *RESTART_MARKS)
        results = replay("Restart", marks, observer, [reconnected(20)])
        return results["Cash and position after fills"]

    def test_one_round_trip_moves_usd_by_price_and_fees(self):
        status, evidence = self.verdict()
        self.assertEqual(status, "PASS")
        self.assertIn("EUR and USD flow 0 -6.0000", evidence)
        self.assertIn("positions as before", evidence)

    def test_cash_is_not_judged_before_an_update_is_due(self):
        status, evidence = self.verdict(final=BEFORE, recorded=101)
        self.assertEqual(status, "INCONCLUSIVE")
        self.assertIn("the ledger update may not be due yet", evidence)

    def test_wrong_cash_position_or_fee_fails(self):
        cases = (
            ({"final": BEFORE}, "USD cash moved 0.00, the executions -6.0"),
            (
                {"final": "EUR:19900.00,USD:49994.00"},
                "EUR cash moved 20000.00, the executions 0",
            ),
            (
                {"positions": "EUR/USD.IDEALPRO:20000:USD"},
                "position EUR/USD.IDEALPRO was 0 and is 20000",
            ),
            ({"listing_fee": 3}, "fee differs from TWS"),
        )
        for arguments, problem in cases:
            with self.subTest(problem=problem):
                status, evidence = self.verdict(**arguments)
                self.assertEqual(status, "FAIL")
                self.assertIn(problem, evidence)
