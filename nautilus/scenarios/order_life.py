"""An order from submit to fill: accept, modify, cancel, then a round trip."""

import orders
from runner import Phase, Scenario, Step


def submit_resting(s):
    s.memo["resting"] = orders.limit(s, s.model.OrderSide.BUY, orders.FAR)


def accepted(s):
    order_id = s.memo["resting"]
    listed = orders.tws_open()
    state = orders.status(s, order_id)
    return state == "ACCEPTED" and listed == 1, f"status={state} TWS open orders={listed}"


def modify(s):
    s.memo["before"] = orders.order(s, s.memo["resting"]).price
    orders.modify(s, s.memo["resting"], orders.FAR * 1.25)


def modified(s):
    order = orders.order(s, s.memo["resting"])
    updated = "OrderUpdated" in s.events.get(s.memo["resting"], [])
    return (
        updated and order.price < s.memo["before"],
        f"price {s.memo['before']} then {order.price} OrderUpdated={updated}",
    )


def cancel(s):
    orders.cancel(s, s.memo["resting"])


def canceled(s):
    state = orders.status(s, s.memo["resting"])
    listed = orders.tws_open()
    return state == "CANCELED" and listed == 0, f"status={state} TWS open orders={listed}"


def buy(s):
    s.memo["buy"] = orders.limit(s, s.model.OrderSide.BUY, -orders.THROUGH)


def bought(s):
    state = orders.status(s, s.memo["buy"])
    held = orders.position(s)
    return state == "FILLED" and held == orders.QUANTITY, f"status={state} position={held:g}"


def sell(s):
    s.memo["sell"] = orders.limit(s, s.model.OrderSide.SELL, -orders.THROUGH)


def sold(s):
    state = orders.status(s, s.memo["sell"])
    held = orders.position(s)
    return state == "FILLED" and held == 0, f"status={state} position={held:g}"


SCENARIO = Scenario(
    question="Does an order go through accept, modify, cancel, and fill with one event each?",
    expected="each change reaches both the node and TWS",
    places="one resting EUR/USD buy of 20,000, then a filled buy and sell of 20,000",
    duration="about 1 minute",
    needs="FX market open",
    phases=(
        Phase(
            (
                Step(
                    "submit a buy limit 2% below the market",
                    "accepted, and TWS lists it",
                    accepted,
                    submit_resting,
                ),
                Step("modify its price", "OrderUpdated with the new price", modified, modify),
                Step("cancel it", "canceled, and TWS lists no open order", canceled, cancel),
                Step("buy 20,000 through the ask", "filled, position +20,000", bought, buy),
                Step("sell 20,000 through the bid", "filled, position flat", sold, sell),
            )
        ),
    ),
)
