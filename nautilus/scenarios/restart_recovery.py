"""An order left working while the node restarts."""

import orders
import tws
from runner import EXEC_CLIENT_ID, Phase, Scenario, Step


def open_of_node():
    return [o for o in tws.open_orders() if o["client_id"] == str(EXEC_CLIENT_ID)]


def submit(s):
    s.memo["resting"] = orders.limit(s, s.model.OrderSide.BUY, orders.FAR)


def left_working(s):
    state = orders.status(s, s.memo["resting"])
    listed = len(open_of_node())
    return state == "ACCEPTED" and listed == 1, f"status={state} TWS open orders={listed}"


def recovered(s):
    open_orders = s.cache.orders_open()
    listed = len(open_of_node())
    states = [f"{o.client_order_id} {o.status}" for o in open_orders]
    if len(open_orders) == 1:
        s.memo["recovered"] = str(open_orders[0].client_order_id)
    return (
        len(open_orders) == 1 and listed == 1,
        f"node open orders={states} TWS open orders={listed}",
    )


def cancel(s):
    if "recovered" in s.memo:
        orders.cancel(s, s.memo["recovered"])


def canceled(s):
    if "recovered" not in s.memo:
        return None, "no recovered order to cancel"
    state = orders.status(s, s.memo["recovered"])
    listed = len(open_of_node())
    return state == "CANCELED" and listed == 0, f"status={state} TWS open orders={listed}"


SCENARIO = Scenario(
    question="Does a restarted node take back its working order and cancel it?",
    expected="one open order in the new node, canceled on request",
    places="one resting EUR/USD buy of 20,000, left open across the node restart",
    duration="about 1 minute",
    needs="FX market open",
    phases=(
        Phase(
            (
                Step(
                    "submit a buy limit 2% below the market and stop the node",
                    "accepted, and TWS lists it",
                    left_working,
                    submit,
                ),
            ),
            keep_orders=True,
        ),
        Phase(
            (
                Step(
                    "start a new node, which reconciles with TWS",
                    "the new node holds the one order as open",
                    recovered,
                    seconds=5,
                ),
                Step("cancel it", "canceled, and TWS lists no open order", canceled, cancel),
            ),
            claim_orders=True,
        ),
    ),
)
