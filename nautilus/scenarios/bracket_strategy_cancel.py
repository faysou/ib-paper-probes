"""A strategy cancel that races the submit of its own bracket."""

import orders
from runner import Phase, Scenario, Step


def cancel_at_once(s):
    s.memo["first"] = orders.bracket(s, refused="sl")
    orders.cancel(s, s.memo["first"]["entry"])


def first_ended(s):
    return orders.all_closed(s, s.memo["first"])


def cancel_shortly_after(s):
    s.memo["second"] = orders.bracket(s, refused="sl")
    s.later(0.03, lambda: orders.cancel(s, s.memo["second"]["entry"]))


def second_ended(s):
    return orders.all_closed(s, s.memo["second"])


def cancel_accepted(s):
    s.memo["third"] = orders.bracket(s)
    s.later(0.03, lambda: orders.cancel(s, s.memo["third"]["entry"]))


def third_ended(s):
    return orders.all_closed(s, s.memo["third"])


SCENARIO = Scenario(
    question="Does every leg end once when the strategy cancels right after the submit?",
    expected="one end per leg, whether or not the orders reached TWS",
    places="three EUR/USD brackets of 20,000, entries 2% below the market; nothing fills",
    duration="about 1 minute",
    needs="FX market open, and an adapter that cancels the list of a refused leg",
    phases=(
        Phase(
            (
                Step(
                    "cancel the entry in the same call as a submit TWS would refuse",
                    "every leg ends once, and TWS lists no open order",
                    first_ended,
                    cancel_at_once,
                ),
                Step(
                    "cancel the entry 30 ms after a submit TWS refuses",
                    "every leg ends once, and TWS lists no open order",
                    second_ended,
                    cancel_shortly_after,
                    seconds=15,
                ),
                Step(
                    "cancel the entry 30 ms after a good submit",
                    "every leg ends once, and TWS lists no open order",
                    third_ended,
                    cancel_accepted,
                    seconds=15,
                ),
            )
        ),
    ),
)
