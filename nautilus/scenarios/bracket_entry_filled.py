"""A refused stop under a marketable entry, where the fill can beat the cancel."""

import orders
from runner import Phase, Scenario, Step

TRIES = 5


def submit(s):
    s.memo["legs"] = orders.bracket(s, refused="sl", marketable=True)


def outcome(s):
    """Either the cancel wins and nothing is left, or the fill wins and the take profit works."""
    legs = s.memo["legs"]
    states = {leg: orders.status(s, order_id) for leg, order_id in legs.items()}
    held = orders.position(s)
    listed = orders.tws_open()
    canceled = (
        all(orders.order(s, i).is_closed for i in legs.values()) and held == 0 and listed == 0
    )
    filled = (
        states["entry"] == "FILLED"
        and states["tp"] == "ACCEPTED"
        and held == orders.QUANTITY
        and listed == 1
    )
    if filled:
        s.memo["fill_first"] = True
    order_of_events = "fill first" if filled else "cancel first" if canceled else "neither"
    return (
        canceled or filled,
        f"{order_of_events}: {orders.describe(s, legs)} TWS open orders={listed} position={held:g}",
    )


def close(s):
    orders.cancel_all(s)
    s.later(4, lambda: orders.flatten(s))


def flat(s):
    listed = orders.tws_open()
    held = orders.position(s)
    return listed == 0 and held == 0, f"TWS open orders={listed} position={held:g}"


def fill_seen(s):
    if s.memo.get("fill_first"):
        return True, f"the entry filled before its cancel at least once in {TRIES} tries"
    return None, f"the cancel beat the fill in all {TRIES} tries"


def tries():
    steps = []
    for number in range(1, TRIES + 1):
        steps.append(
            Step(
                f"try {number}: marketable bracket whose stop TWS refuses",
                "cancel first leaves nothing; fill first leaves the take profit working",
                outcome,
                submit,
            )
        )
        steps.append(Step(f"try {number}: close", "no open order, flat", flat, close, seconds=10))
    steps.append(Step("fill before cancel", "seen at least once", fill_seen, seconds=1))
    return tuple(steps)


SCENARIO = Scenario(
    question="What is left when a refused bracket's entry fills before the adapter can cancel it?",
    expected="the adapter cancels nothing after a fill, so the take profit stays working",
    places=f"up to {TRIES} EUR/USD brackets of 20,000 with marketable entries, each sold back",
    duration="about 2 minutes",
    needs="FX market open, and an adapter that cancels the list of a refused leg",
    phases=(Phase(tries()),),
)
