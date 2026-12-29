"""A bracket that TWS accepts: resting, modified, canceled, then with a filled entry."""

import orders
from runner import Phase, Scenario, Step


def submit_resting(s):
    s.memo["resting"] = orders.bracket(s)


def working(s):
    legs = s.memo["resting"]
    listed = orders.tws_open()
    states = [orders.status(s, order_id) for order_id in legs.values()]
    return (
        all(state == "ACCEPTED" for state in states) and listed == 3,
        f"{orders.describe(s, legs)} TWS open orders={listed}",
    )


def modify_take_profit(s):
    target = s.memo["resting"]["tp"]
    s.memo["before"] = orders.order(s, target).price
    orders.modify(s, target, -orders.FAR * 1.5)


def modified(s):
    target = s.memo["resting"]["tp"]
    after = orders.order(s, target).price
    updated = "OrderUpdated" in s.events.get(target, [])
    return (
        updated and after != s.memo["before"],
        f"take profit {s.memo['before']} then {after} OrderUpdated={updated}",
    )


def cancel_entry(s):
    orders.cancel(s, s.memo["resting"]["entry"])


def all_canceled(s):
    return orders.all_closed(s, s.memo["resting"])


def submit_marketable(s):
    s.memo["filled"] = orders.bracket(s, marketable=True)


def exits_working(s):
    legs = s.memo["filled"]
    states = {leg: orders.status(s, order_id) for leg, order_id in legs.items()}
    listed = orders.tws_open()
    holds = (
        states["entry"] == "FILLED"
        and states["sl"] == "ACCEPTED"
        and states["tp"] == "ACCEPTED"
        and listed == 2
    )
    return (
        holds,
        f"{orders.describe(s, legs)} TWS open orders={listed} position={orders.position(s):g}",
    )


def close(s):
    orders.cancel_all(s)
    s.later(4, lambda: orders.flatten(s))


def closed(s):
    legs = s.memo["filled"]
    states = [orders.status(s, legs[leg]) for leg in ("sl", "tp")]
    listed = orders.tws_open()
    return (
        states == ["CANCELED", "CANCELED"] and listed == 0 and orders.position(s) == 0,
        f"{orders.describe(s, legs)} TWS open orders={listed} position={orders.position(s):g}",
    )


SCENARIO = Scenario(
    question="Does a bracket TWS accepts stay linked from submit to close?",
    expected="three working legs, a modify, one cancel for all, and both exits kept after a fill",
    places="two EUR/USD brackets of 20,000; the second entry fills and is sold back",
    duration="about 1 minute",
    needs="FX market open",
    phases=(
        Phase(
            (
                Step(
                    "submit a bracket with its entry 2% below the market",
                    "all three legs accepted, and TWS lists three orders",
                    working,
                    submit_resting,
                ),
                Step(
                    "modify the take profit",
                    "OrderUpdated with the new price",
                    modified,
                    modify_take_profit,
                ),
                Step(
                    "cancel the entry",
                    "every leg ends once, and TWS lists no open order",
                    all_canceled,
                    cancel_entry,
                ),
                Step(
                    "submit a bracket with its entry through the ask",
                    "the entry fills and both exits keep working",
                    exits_working,
                    submit_marketable,
                ),
                Step(
                    "cancel both exits and sell the position back",
                    "both canceled, position flat",
                    closed,
                    close,
                    seconds=12,
                ),
            )
        ),
    ),
)
