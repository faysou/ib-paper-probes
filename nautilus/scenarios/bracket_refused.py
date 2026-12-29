"""A bracket with one exit that TWS refuses, its entry resting."""

import orders
from runner import Phase, Scenario, Step


def refused_stop(s):
    s.memo["sl"] = orders.bracket(s, refused="sl")


def stop_closed(s):
    return orders.all_closed(s, s.memo["sl"])


def refused_take_profit(s):
    s.memo["tp"] = orders.bracket(s, refused="tp")


def take_profit_closed(s):
    return orders.all_closed(s, s.memo["tp"])


SCENARIO = Scenario(
    question="Does a refused exit take the whole bracket with it?",
    expected="every leg ends exactly once and TWS keeps no order",
    places="two EUR/USD brackets of 20,000, entries 2% below the market; nothing fills",
    duration="about 1 minute",
    needs="FX market open, and an adapter that cancels the list of a refused leg",
    phases=(
        Phase(
            (
                Step(
                    "submit a bracket whose stop TWS refuses",
                    "every leg rejected or canceled once, and TWS lists no open order",
                    stop_closed,
                    refused_stop,
                    seconds=15,
                ),
                Step(
                    "submit a bracket whose take profit TWS refuses",
                    "every leg rejected or canceled once, and TWS lists no open order",
                    take_profit_closed,
                    refused_take_profit,
                    seconds=15,
                ),
            )
        ),
    ),
)
