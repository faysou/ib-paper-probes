import unittest

from saved_logs import CUT_MARKS, UPDATES, replay, stamp


class Acknowledgement(unittest.TestCase):
    ORDER = "O-20261208-095800-001-000-2"

    def verdict(self, events):
        observer = [
            f"{stamp(1)} ORDER cut-fill-exit submit {self.ORDER} SELL 20000",
            *events,
        ]
        return replay("Cut", CUT_MARKS, observer, [])["Acceptance timing"]

    def test_an_order_filled_before_its_acknowledgement_needs_no_accepted(self):
        filled = (
            f"{stamp(2)} ORDER cut-fill-exit Filled "
            f"OrderFilled(client_order_id={self.ORDER}, last_qty=20000)"
        )
        status, evidence = self.verdict([filled])
        self.assertEqual(status, "PASS")
        self.assertIn("filled before its acknowledgement", evidence)
        self.assertEqual(self.verdict([])[0], "INCONCLUSIVE")


class CancelNotes(unittest.TestCase):
    def results(self, line):
        order = "O-20261208-095800-001-000-2"
        observer = [
            f"{stamp(1)} ORDER resting submit {order} BUY 20000",
            f"{stamp(150)} CANCEL shutdown {order}",
            f"{stamp(170)} NODE STOPPED",
            f"{stamp(171)} LEFTOVER none: 0 orders from this phase open at TWS",
        ]
        canceled = f"OrderCanceled(client_order_id={order}, account_id=x)"
        node = [
            f"{stamp(160)} [INFO] OUTAGE-001.RECON: <--[EVT] {canceled}",
            f"{stamp(161)} [WARN] OUTAGE-001.{UPDATES} {line}",
        ]
        return replay("Cut", CUT_MARKS, observer, node)["Shutdown cancels"]

    def test_a_cancel_that_cannot_go_out_again_fails(self):
        status, evidence = self.results("Cannot cancel IB order ID 7 again: the send timed out")
        self.assertEqual(status, "FAIL")
        self.assertIn("cancel failed node.log:2", evidence)

    def test_an_order_list_that_cannot_be_cancelled_is_noted(self):
        status, evidence = self.results(
            "Cannot cancel the linked order list of order O-1: the task group is closed"
        )
        self.assertEqual(status, "PASS")
        self.assertIn("order list not cancelled node.log:2", evidence)

    def test_a_cancel_sent_again_is_noted(self):
        status, evidence = self.results(
            "TWS works IB order ID 7, whose cancel it had not confirmed, so the cancel "
            "goes out again"
        )
        self.assertEqual(status, "PASS")
        self.assertIn("cancel sent again node.log:2", evidence)
