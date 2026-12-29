import sys
import unittest
from datetime import date
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scenarios"))

from fills import Fill, compare  # noqa: E402
from futures import contract_months  # noqa: E402


def execution(quantity, price, commission=0.61):
    return {"quantity": quantity, "price": price, "commission": commission}


def fill(trade_id, quantity, price, commission=0.61, order_id="O-1"):
    return Fill(trade_id, order_id, "PROBE-001", quantity, price, commission)


EXECUTIONS = {"a.01.01": execution(1.0, 7450.25), "b.01.01": execution(-2.0, 7500.5, 1.22)}


class Comparison(unittest.TestCase):
    def test_each_execution_held_once_is_clean(self):
        # A combo leg fill carries the leg's number behind the execution ID
        fills = [fill("a.01.01", 1.0, 7450.25), fill("b.01.01-1", -2.0, 7500.5, 1.22)]
        result = compare(fills, EXECUTIONS, EXECUTIONS)
        self.assertEqual(
            (result.missing, result.unknown, result.twice, result.differ), ([], [], [], [])
        )

    def test_a_lost_fill_and_a_synthetic_one(self):
        synthetic = fill("9b0c6f1e-position", -1.0, 7449.0, None)
        result = compare([fill("a.01.01", 1.0, 7450.25), synthetic], EXECUTIONS, EXECUTIONS)
        self.assertEqual(result.missing, ["b.01.01"])
        self.assertEqual(result.unknown, [synthetic])
        self.assertFalse(result.clean())

    def test_a_fill_counted_twice_and_one_without_its_commission(self):
        fills = [
            fill("a.01.01", 1.0, 7450.25),
            fill("a.01.01-1", 1.0, 7450.25, order_id="O-2"),
            fill("b.01.01", -2.0, 7500.5, None),
        ]
        result = compare(fills, EXECUTIONS, EXECUTIONS)
        self.assertEqual(result.twice, ["a.01.01"])
        self.assertEqual(result.differ, [("b.01.01", fills[2], EXECUTIONS["b.01.01"])])

    def test_a_fill_the_node_need_not_hold_is_not_missing(self):
        result = compare([fill("a.01.01", 1.0, 7450.25)], EXECUTIONS, ["a.01.01"])
        self.assertTrue(result.clean())


class Months(unittest.TestCase):
    def test_the_two_nearest_months_that_have_not_expired(self):
        cases = (
            # The third Friday of December 2026 is the 18th
            (date(2026, 12, 18), (("MESZ6", "MESZ26.CME"), ("MESH7", "MESH27.CME"))),
            (date(2026, 12, 19), (("MESH7", "MESH27.CME"), ("MESM7", "MESM27.CME"))),
        )
        for today, expected in cases:
            with self.subTest(today=today):
                self.assertEqual(contract_months(today), expected)
