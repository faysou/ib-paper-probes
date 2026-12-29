"""An order that ends while the node is disconnected, then cancelled on the new connection."""

import time

import orders
import tws
from runner import EXEC_CLIENT_ID, Phase, Scenario, Step

# TWS answers a cancel of a finished order with 10148 for a while and with 10147 later: after some
# 15 s for a cancelled order and some 48 s for a filled one. The adapter's next connection attempt
# after these delays comes 19 s and 53 s after the cut.
AWAY_CANCELLED = 15
AWAY_FILLED = 45


def open_of_node():
    return [o for o in tws.open_orders() if o["client_id"] == str(EXEC_CLIENT_ID)]


def submit(s):
    s.memo["resting"] = orders.limit(s, s.model.OrderSide.BUY, orders.FAR)


def left_working(s):
    state = orders.status(s, s.memo["resting"])
    listed = len(open_of_node())
    return state == "ACCEPTED" and listed == 1, f"status={state} TWS open orders={listed}"


def pending_cancels(s, order_id):
    return s.events.get(order_id, []).count("OrderPendingCancel")


def cancel_once_back(s, order_id):
    """Restores the connection and cancels the order as soon as the adapter takes a cancel."""
    s.memo["answered"] = s.relay.not_found
    s.relay.restore()
    sent = pending_cancels(s, order_id)
    deadline = time.monotonic() + 30

    def again():
        if (
            orders.order(s, order_id).is_closed
            or pending_cancels(s, order_id) > sent
            or time.monotonic() > deadline
        ):
            return
        # A cancel of one order looks it up among TWS's open orders and stops there, while a
        # cancel all sends its order ID. The adapter drops it until its connection is back.
        s.cancel_all_orders(orders.instrument_id(s.model), client_id=s.client, strategy_only=False)
        s.later(0.05, again)

    again()


def cancel_while_away(s):
    listed = open_of_node()
    s.relay.cut()
    with tws.Tws(EXEC_CLIENT_ID) as second:
        for order in listed:
            second.cancel_order(order["order_id"])
        time.sleep(1)
    s.later(AWAY_CANCELLED, lambda: cancel_once_back(s, s.memo["resting"]))


def fill_while_away(s):
    s.memo["held"] = orders.position(s)
    s.relay.mute()
    order_id = s.memo["marketable"] = orders.limit(s, s.model.OrderSide.BUY, -orders.THROUGH)

    # The node sends the order only after this step returns, so the cut comes later
    def cut():
        s.relay.cut()
        s.later(AWAY_FILLED, lambda: cancel_once_back(s, order_id))

    s.later(3, cut)


def ended(s, order_id, expected):
    """The order ended once as `expected`, after TWS answered its cancel with 10147."""
    state = orders.status(s, order_id)
    ends = [event for event in s.events.get(order_id, []) if event in orders.ENDED]
    listed = len(open_of_node())
    answered = s.relay.not_found - s.memo.get("answered", s.relay.not_found)
    filled = orders.order(s, order_id).filled_qty.as_double()
    evidence = (
        f"status={state} filled={filled:g} terminal events={ends} TWS open orders={listed} "
        f"10147 replies={answered}"
    )
    correct = state == expected and len(ends) == 1 and listed == 0
    # Without a 10147 the run did not reach the case
    return (None if correct and not answered else correct), evidence


def cancelled(s):
    return ended(s, s.memo["resting"], "CANCELED")


def filled(s):
    result, evidence = ended(s, s.memo["marketable"], "FILLED")
    bought = orders.position(s) - s.memo["held"]
    complete = bought == orders.QUANTITY
    return (result if complete else False), f"{evidence} position change={bought:g}"


SCENARIO = Scenario(
    question="Does the node end an order that finished while it was disconnected, when its cancel draws 10147?",
    expected="each order ends once, as cancelled or as filled with its position",
    places="a resting and a marketable EUR/USD buy of 20,000; the position is flattened",
    duration="about 3 minutes",
    needs="FX market open",
    phases=(
        Phase(
            (
                Step(
                    "submit a buy limit 2% below the market",
                    "accepted, and TWS lists it",
                    left_working,
                    submit,
                ),
                Step(
                    "cut the node's connection, cancel as a second client, restore 15 s later, and cancel",
                    "canceled once, after a 10147",
                    cancelled,
                    cancel_while_away,
                    seconds=35,
                ),
                Step(
                    "keep back TWS's replies, submit a marketable buy, cut, restore 45 s later, and cancel",
                    "filled once, after a 10147, with 20,000 more held",
                    filled,
                    fill_while_away,
                    seconds=70,
                ),
            ),
            relay=True,
        ),
    ),
)
