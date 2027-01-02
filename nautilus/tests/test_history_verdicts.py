import io
import sys
import unittest
from contextlib import redirect_stdout
from dataclasses import replace
from datetime import UTC, date, datetime
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scenarios"))

import history_at_start as history  # noqa: E402
import runner  # noqa: E402
import tws  # noqa: E402
from fills import Fill, node_fills  # noqa: E402
from history_at_start import (  # noqa: E402
    Contract,
    Difference,
    Held,
    Listing,
    Node,
    changes,
    differences,
)

MES = Contract("MESH7 FUT", 11, "FUT")
VOD = Contract("VOD STK", 22, "STK", magnifier=100)
SPY = Contract("SPY STK", 33, "STK")
EUR = Contract("EUR.USD CASH", 44, "CASH")
SPREAD = Contract("MES BAG", 55, "BAG")
NEAR_LEG = Contract("MESM7 FUT", 66, "FUT")
FAR_LEG = Contract("MESU7 FUT", 77, "FUT")
INFERRED_ID = "6f1c1e9a-1f4b-5f3e-9d59-3b1b1a6f2c10"


def execution(contract, quantity, price, commission=0.62, perm_id=1):
    local_symbol, security_type = contract.label.split()
    return {
        "contract_id": contract.contract_id,
        "symbol": local_symbol,
        "security_type": security_type,
        "currency": "USD",
        "local_symbol": local_symbol,
        "quantity": quantity,
        "price": price,
        "perm_id": perm_id,
        "client_id": "926",
        "commission": commission,
    }


def held(contract, trade_id, quantity, price, commission=0.62, reconciliation=False):
    fill = Fill(trade_id, f"O-{trade_id}", "EXTERNAL", quantity, price, commission)
    return Held(fill, contract, reconciliation)


def position_row(contract, quantity):
    local_symbol, security_type = contract.label.split()
    return {
        "contract_id": contract.contract_id,
        "local_symbol": local_symbol,
        "security_type": security_type,
        "quantity": quantity,
    }


def listing(executions, positions=(), orders=(1, 2, 3), days=7):
    return Listing(date(2027, 1, 2), days, executions, tuple(positions), frozenset(orders))


def node(fills=(), positions=(), realized=None, loaded=(11, 22, 33, 44, 55, 66, 77)):
    return Node(tuple(fills), tuple(positions), realized or {}, frozenset(loaded))


class Fills(unittest.TestCase):
    def test_each_execution_held_once_is_no_difference(self):
        executions = {
            "a.01": execution(MES, 1.0, 7450.25),
            # TWS lists the pence price, and the node holds pounds
            "b.01": execution(VOD, 2.0, 150.0, 3.0),
            # A combo's own execution has no commission report
            "c.01": execution(SPREAD, 1.0, -40.5, None, perm_id=2),
            "d.01": execution(NEAR_LEG, 1.0, 7450.0, perm_id=2),
            "e.01": execution(FAR_LEG, -1.0, 7490.5, perm_id=2),
        }
        fills = [
            held(MES, "a.01", 1.0, 7450.25),
            held(VOD, "b.01", 2.0, 1.5, 3.0),
            held(SPREAD, "c.01", 1.0, -40.5, 0.0),
            held(NEAR_LEG, "d.01-0", 1.0, 7450.0),
            held(FAR_LEG, "e.01-1", -1.0, 7490.5),
        ]
        positions = [(MES, 1.0), (VOD, 2.0), (NEAR_LEG, 1.0), (FAR_LEG, -1.0)]
        venue = [position_row(contract, quantity) for contract, quantity in positions]
        self.assertEqual(differences(listing(executions, venue), node(fills, positions)), [])

    def test_each_missing_execution_has_a_reason_and_only_an_unlisted_order_is_documented(self):
        executions = {
            "listed.01": execution(MES, 1.0, 7450.25, perm_id=1),
            "unlisted.01": execution(MES, -1.0, 7451.0, perm_id=9),
            "combo.01": execution(SPREAD, 1.0, -40.5, None, perm_id=8),
            "leg.01": execution(NEAR_LEG, 1.0, 7450.0, perm_id=8),
            "exercise.01": execution(SPY, 100.0, 500.0, None, perm_id=7),
            "unloaded.01": execution(VOD, 2.0, 150.0, 3.0, perm_id=1),
        }
        empty = node(loaded=(11, 33, 55, 66))
        exercise = "execution without a commission report (exercise, assignment, lapse) not held"
        for days, suffix, documented in (
            (7, ", IB no longer lists its order", history.UNLISTED_ORDER),
            # Without a lookback, nothing documents a dropped fill
            (0, "", None),
        ):
            with self.subTest(days=days):
                rows, _ = history.fill_differences(listing(executions, days=days), empty)
                self.assertEqual(
                    sorted((r.reason, r.contract, r.detail, r.documented) for r in rows),
                    sorted(
                        [
                            ("execution not held", "MESH7 FUT", "listed.01 1 @ 7450.25", None),
                            (
                                f"execution not held{suffix}",
                                "MESH7 FUT",
                                "unlisted.01 -1 @ 7451",
                                documented,
                            ),
                            (
                                f"combo's own execution not held{suffix}",
                                "MES BAG",
                                "combo.01 1 @ -40.5",
                                documented,
                            ),
                            ("combo leg execution not held", "MESM7 FUT", "leg.01 1 @ 7450", None),
                            (exercise, "SPY STK", "exercise.01 100 @ 500", None),
                            (
                                "execution not held, contract not loaded",
                                "VOD STK",
                                "unloaded.01 2 @ 150",
                                None,
                            ),
                        ]
                    ),
                )

    def test_twice_other_values_and_another_contract(self):
        executions = {
            "a.01": execution(MES, 1.0, 7450.25),
            "b.01": execution(MES, 1.0, 7450.5),
            "c.01": execution(VOD, 2.0, 150.0, 3.0),
        }
        fills = [
            held(MES, "a.01", 1.0, 7450.25),
            held(MES, "a.01-1", 1.0, 7450.25),
            held(SPY, "b.01", 1.0, 7450.5),
            # The price in pence where the node should hold pounds
            held(VOD, "c.01", 2.0, 150.0, 3.0),
        ]
        rows, _ = history.fill_differences(listing(executions), node(fills))
        self.assertEqual(
            rows,
            [
                Difference("execution held twice", "MESH7 FUT", "a.01"),
                Difference(
                    "quantity, price, or commission differs",
                    "VOD STK",
                    "c.01: node 2 @ 150 commission 3.0, expected 2 @ 1.5 commission 3",
                ),
                Difference("execution booked on another contract", "MESH7 FUT", "b.01 on SPY STK"),
            ],
        )

    def test_a_commission_without_a_report_must_be_zero(self):
        executions = {"c.01": execution(SPREAD, 1.0, -40.5, None)}
        rows, _ = history.fill_differences(
            listing(executions), node([held(SPREAD, "c.01", 1.0, -40.5, 1.24)])
        )
        self.assertEqual([row.reason for row in rows], ["quantity, price, or commission differs"])

    def test_a_fill_tws_does_not_list_refutes_unless_the_engine_made_it(self):
        cases = (
            (
                held(SPY, "S-17f0-1a2b3c4d", 1.0, 5.0),
                "made up from a position report",
                history.FROM_POSITION,
            ),
            (
                held(SPY, INFERRED_ID, 1.0, 5.0, reconciliation=True),
                "made up from a position report",
                history.FROM_POSITION,
            ),
            (
                held(SPY, INFERRED_ID, 1.0, 5.0),
                "made up from an order report",
                history.FROM_ORDER,
            ),
            # A UUID of version 4 is no inferred trade ID
            (
                held(SPY, "6f1c1e9a-1f4b-4f3e-9d59-3b1b1a6f2c10", 1.0, 5.0),
                "fill TWS does not list",
                None,
            ),
            (held(SPY, "z.01", 1.0, 5.0), "fill TWS does not list", None),
        )
        for fill, reason, documented in cases:
            with self.subTest(trade_id=fill.fill.trade_id):
                rows, _ = history.fill_differences(listing({}), node([fill]))
                self.assertEqual(
                    rows, [Difference(reason, "SPY STK", fill.fill.describe(), documented)]
                )


class Positions(unittest.TestCase):
    def test_each_contract_adds_up_to_the_position_of_tws(self):
        venue = [position_row(SPY, 345.0), position_row(VOD, 2.0), position_row(EUR, 9000.0)]
        # Two positions of one contract, and one TWS does not have
        rows = differences(
            listing({}, venue), node(positions=[(SPY, 300.0), (SPY, 45.0), (MES, -1.0)])
        )
        self.assertEqual(
            rows,
            [
                Difference("position differs from TWS", "MESH7 FUT", "node -1, TWS 0"),
                Difference("position differs from TWS", "VOD STK", "node 0, TWS 2"),
            ],
        )

    def test_a_currency_pair_is_compared_with_its_executions(self):
        executions = {"f.01": execution(EUR, 20000.0, 1.05, 2.0)}
        fills = [held(EUR, "f.01", 20000.0, 1.05, 2.0)]
        reason = "currency pair position differs from the net of its executions"
        cases = (
            # Lookback days, node position, documented; `None` for no difference
            (7, 20000.0, None),
            (7, 0.0, (history.CURRENCY_POSITION,)),
            (7, 40000.0, (None,)),
            (0, 0.0, (None,)),
        )
        for days, quantity, expected in cases:
            with self.subTest(days=days, quantity=quantity):
                positions = [(EUR, quantity)] if quantity else []
                rows = differences(listing(executions, days=days), node(fills, positions))
                detail = f"node {quantity:g}, net of the listed executions 20000"
                self.assertEqual(
                    rows,
                    [Difference(reason, "EUR.USD CASH", detail, d) for d in expected or ()],
                )

    def test_a_dropped_currency_execution_is_not_part_of_the_net(self):
        executions = {"f.01": execution(EUR, 20000.0, 1.05, 2.0, perm_id=9)}
        rows = differences(listing(executions), node())
        self.assertEqual(
            [(row.reason, row.documented) for row in rows],
            [
                (
                    "currency pair execution not held, IB no longer lists its order",
                    history.UNLISTED_ORDER,
                )
            ],
        )


class Restart(unittest.TestCase):
    def test_nothing_may_change(self):
        first = held(MES, "a.01", 1.0, 7450.25)
        second = held(MES, "b.01", -1.0, 7451.0)
        before = node([first], [(MES, 1.0)], {"MESH27.CME": "-1.24 USD"})
        after = node([second], [(SPY, 2.0)], {"MESH27.CME": "2.51 USD"})
        self.assertEqual(
            changes(before, after),
            [
                Difference("fill gone after the restart", "MESH7 FUT", first.fill.describe()),
                Difference("fill new after the restart", "MESH7 FUT", second.fill.describe()),
                Difference("position changed over the restart", "MESH7 FUT", "1 before, 0 after"),
                Difference("position changed over the restart", "SPY STK", "0 before, 2 after"),
                Difference(
                    "realized PnL changed over the restart",
                    "MESH27.CME",
                    "-1.24 USD before, 2.51 USD after",
                ),
            ],
        )
        self.assertEqual(changes(before, before), [])

    def test_a_commission_or_strategy_that_changes_is_a_change(self):
        first = held(MES, "a.01", 1.0, 7450.25)
        for change in ({"commission": 0.0}, {"strategy_id": "PROBE-001"}):
            with self.subTest(change=change):
                other = replace(first, fill=replace(first.fill, **change))
                self.assertEqual(
                    [row.reason for row in changes(node([first]), node([other]))],
                    ["fill gone after the restart", "fill new after the restart"],
                )


class Verdicts(unittest.TestCase):
    def judge(self, listed, held_node, later=None, before=None, now=date(2027, 1, 2)):
        history.LISTING["tws"] = listed
        clock = Mock(wraps=datetime)
        clock.now.return_value = datetime(now.year, now.month, now.day, 12, tzinfo=UTC)
        with (
            patch.object(history, "datetime", clock),
            patch.object(
                tws, "executions", return_value=listed.executions if later is None else later
            ),
        ):
            return history.judge(held_node, before)

    def test_only_documented_differences_confirm(self):
        executions = {"a.01": execution(MES, 1.0, 7450.25, perm_id=9)}
        result, evidence = self.judge(listing(executions), node())
        self.assertIs(result, True)
        self.assertEqual(
            evidence.split("\n    "),
            [
                "listed executions=1 node fills=0 node open positions=0 TWS positions=0 "
                "differences=0 documented=1",
                "documented, 1 x execution not held, IB no longer lists its order [MESH7 FUT: 1]",
                f'  guide: "{history.UNLISTED_ORDER}"',
                "  MESH7 FUT: a.01 1 @ 7450.25",
            ],
        )

    def test_a_difference_or_a_change_refutes(self):
        executions = {"a.01": execution(MES, 1.0, 7450.25)}
        clean = node([held(MES, "a.01", 1.0, 7450.25)])
        self.assertIs(self.judge(listing(executions), clean)[0], True)
        self.assertIs(self.judge(listing(executions), node())[0], False)
        before = node(clean.fills, realized={"MESH27.CME": "1.00 USD"})
        self.assertIs(self.judge(listing(executions), clean, before=before)[0], False)

    def test_an_execution_or_a_new_day_during_the_run_observes_nothing(self):
        executions = {"a.01": execution(MES, 1.0, 7450.25)}
        for later, now in (
            ({**executions, "b.01": executions["a.01"]}, date(2027, 1, 2)),
            ({}, date(2027, 1, 3)),
        ):
            with self.subTest(now=now):
                self.assertIs(self.judge(listing(executions), node(), later, now=now)[0], None)


class Asking(unittest.TestCase):
    def read(self, replies, days):
        rows = [position_row(SPY, 345.0), position_row(MES, 0.0)]
        with (
            patch.object(tws, "executions", side_effect=replies) as executions,
            patch.object(tws, "position_rows", return_value=rows),
            patch.object(tws, "listed_orders", return_value={5}),
        ):
            result = history.read_listing(days, date(2027, 1, 2))
        return result, [call.args for call in executions.call_args_list]

    def test_a_range_without_an_end_falls_back_to_the_current_day(self):
        cases = (
            # Replies, days wanted, days read, requests
            ([{"a.01": {}}], 7, 7, [(7,)]),
            ([None, {"a.01": {}}], 7, 0, [(7,), ()]),
            ([{"a.01": {}}], 0, 0, [()]),
        )
        for replies, wanted, read, requests in cases:
            with self.subTest(wanted=wanted, replies=replies):
                result, sent = self.read(replies, wanted)
                self.assertEqual(
                    result,
                    Listing(
                        date(2027, 1, 2),
                        read,
                        {"a.01": {}},
                        (position_row(SPY, 345.0),),
                        frozenset({5}),
                    ),
                )
                self.assertEqual(sent, requests)

    def test_no_execution_leaves_nothing_to_observe(self):
        cases = (
            ({}, 0, "TWS lists no execution of the current UTC day, so no node starts"),
            ({}, 6, "TWS lists no execution of the last 6 days and today, so no node starts"),
            ({"a.01": execution(MES, 1.0, 7450.25)}, 0, None),
        )
        for executions, days, reason in cases:
            with (
                self.subTest(days=days, executions=len(executions)),
                patch.object(history, "read_listing", return_value=listing(executions, days=days)),
                redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(history.nothing_listed(), reason)

    def test_days_wanted(self):
        for value, expected in ((None, 6), ("0", 0), ("3", 3)):
            environment = {} if value is None else {"HISTORY_DAYS": value}
            with self.subTest(value=value), patch.dict("os.environ", environment, clear=True):
                self.assertEqual(history.wanted_days(), expected)
        for value in ("7", "-1", "week"):
            with self.subTest(value=value), patch.dict("os.environ", {"HISTORY_DAYS": value}):
                with self.assertRaisesRegex(SystemExit, "HISTORY_DAYS must be 0 to 6"):
                    history.wanted_days()

    def test_the_lookback_starts_in_the_first_minute_of_the_first_day(self):
        now = datetime(2027, 1, 2, 7, 30, 1, tzinfo=UTC)
        self.assertEqual(history.lookback_mins(0, now), None)
        # 7 days of 1,440 minutes and 7 h 30 min of today, without the second
        self.assertEqual(history.lookback_mins(7, now), 10530)
        self.assertEqual(history.lookback_mins(1, now), 1890)

    def test_a_scenario_with_nothing_to_observe_starts_nothing(self):
        before = Mock()
        scenario = runner.Scenario(
            "question",
            "expected",
            "nothing",
            "none",
            "none",
            unobservable=lambda: "no execution",
            before=before,
        )
        output = io.StringIO()
        with (
            patch.object(runner, "scenario", return_value=scenario),
            patch.object(runner, "checkout_head", return_value="abc"),
            redirect_stdout(output),
        ):
            self.assertEqual(runner.run("history_at_start"), 0)
        self.assertEqual(
            output.getvalue().splitlines()[-2:],
            ["NOT OBSERVED: no execution", "VERDICT: NOT OBSERVED"],
        )
        before.assert_not_called()


def reader(frames):
    """A TWS connection that receives `frames`, and then nothing until it times out."""
    connection = tws.Tws.__new__(tws.Tws)
    connection.sock = Mock()
    connection.send = Mock()
    replies = iter(frames)

    def receive():
        for fields in replies:
            return fields
        raise TimeoutError

    connection.receive = receive
    return connection


def execution_frame(execution_id, side, shares):
    fields = ["11", "1", "3", "11", "MES", "FUT", "20270319", "0", "", "5", "CME", "USD"]
    fields += ["MESH7", "MES", execution_id, "time", "account", "CME", side, shares, "7450.25"]
    return fields + ["901", "926"]


class Wire(unittest.TestCase):
    def test_executions_with_their_commissions(self):
        connection = reader(
            [
                execution_frame("a.01", "BOT", "2"),
                execution_frame("b.01", "SLD", "1"),
                ["59", "1", "a.01", "1.24", "USD"],
                ["55", "1", "1"],
            ]
        )
        expected = {
            "contract_id": 11,
            "symbol": "MES",
            "security_type": "FUT",
            "currency": "USD",
            "local_symbol": "MESH7",
            "price": 7450.25,
            "perm_id": 901,
            "client_id": "926",
        }
        self.assertEqual(
            connection.executions(6),
            {
                "a.01": {**expected, "quantity": 2.0, "commission": 1.24},
                "b.01": {**expected, "quantity": -1.0, "commission": None},
            },
        )
        connection.send.assert_called_once_with(
            "7", "3", "1", "0", "", "", "", "", "", "", "7", "0"
        )

    def test_no_end_is_none_for_earlier_days_and_an_error_for_today(self):
        with redirect_stdout(io.StringIO()) as output:
            self.assertIsNone(reader([execution_frame("a.01", "BOT", "2")]).executions(6))
        self.assertEqual(output.getvalue(), "TWS sent 1 executions and no end for 6 days back\n")
        with self.assertRaises(TimeoutError):
            reader([]).executions()

    def test_listed_orders_are_the_open_and_the_completed_ones(self):
        open_order = ["5"] + [""] * 23 + ["926", "901"]
        completed = ["101"] + [""] * 22 + ["902", "0"]
        connection = reader([open_order, ["53", "1"], completed, ["102"]])
        self.assertEqual(connection.listed_orders(), {901, 902})


class OrderFilled(SimpleNamespace):
    pass


def filled(trade_id, quantity, event_id, order_id="O-1", commission=1.0):
    money = SimpleNamespace(as_double=lambda: commission)
    return OrderFilled(
        trade_id=trade_id,
        client_order_id=order_id,
        strategy_id="EXTERNAL",
        order_side="OrderSide.BUY",
        last_qty=SimpleNamespace(as_double=lambda: quantity),
        last_px=SimpleNamespace(as_double=lambda: 10.0),
        commission=money,
        event_id=event_id,
    )


class NodeFills(unittest.TestCase):
    def test_the_parts_of_a_split_fill_add_up_and_a_snapshot_repeats_none(self):
        def holder(*events):
            return SimpleNamespace(instrument_id="I", events=lambda: list(events))

        closing = filled("t.01-0", 1.0, "e1")
        # The flip closed 1 and opened 2, and the order holds neither part
        opening = filled("t.01-0", 2.0, "e2")
        # The order holds the whole fill that its position split
        whole = filled("u.01", 3.0, "e3", "O-2", 3.0)
        part = filled("u.01", 1.0, "e3", "O-2")
        cache = SimpleNamespace(
            orders=lambda instrument_id: [holder(whole)],
            positions=lambda instrument_id: [holder(opening, part)],
            position_snapshots=lambda: [holder(closing), holder(closing)],
        )
        self.assertEqual(
            node_fills(cache, "I"),
            [
                Fill("u.01", "O-2", "EXTERNAL", 3.0, 10.0, 3.0),
                Fill("t.01-0", "O-1", "EXTERNAL", 3.0, 10.0, 2.0),
            ],
        )


if __name__ == "__main__":
    unittest.main()
