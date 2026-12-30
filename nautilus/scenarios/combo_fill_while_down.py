"""A calendar spread order that fills while the node is down, and two restarts of the node.

The order rests under a time condition, so TWS releases it after the node stopped. The node keeps
its cache, so a restarted node knows the order.
"""

import futures
import orders
import other_client
from fills import compare, execution_of, node_fills, node_position
from runner import Case, Phase, Scenario, Step

CASE = {}
LEGS = (futures.NEAR, futures.FAR)
INSTRUMENTS = (futures.NEAR_ID, futures.FAR_ID, futures.SPREAD_ID)


def leg(s, symbol):
    return s.model.InstrumentId.from_str(futures.INSTRUMENT_IDS[symbol])


def leg_positions(s, symbol):
    return sorted(
        (str(p.strategy_id), float(p.signed_qty), float(p.avg_px_open))
        for p in s.cache.positions_open(instrument_id=leg(s, symbol))
    )


def legs_match(s):
    """Whether each leg holds TWS's fills of the case, for this strategy, and TWS's position."""
    rows = []
    correct = True
    for symbol in LEGS:
        executions = futures.executions(symbol)
        required = executions.keys() - CASE["case_start"]
        fills = node_fills(s.cache, leg(s, symbol))
        comparison = compare(fills, executions, required)
        held, expected = node_position(s.cache, leg(s, symbol)), futures.position(symbol)
        positions = leg_positions(s, symbol)
        strategy = str(s.strategy_id)
        owned = all(
            f.strategy_id == strategy for f in fills if execution_of(f, executions) in required
        )
        owned &= all(position[0] == strategy for position in positions)
        correct &= comparison.clean() and held == expected and owned
        rows.append(
            f"{symbol}: node position={held:g} TWS position={expected:g}; {comparison.describe()}"
        )
        of_case = [
            f"{f.describe()} commission={f.commission}"
            for f in fills
            if execution_of(f, executions) in required
        ]
        rows.append(
            f"  node positions (strategy, quantity, entry): {positions}; "
            f"node fills of the case's executions: {'; '.join(of_case) or 'none'}"
        )
        rows.append(
            "  TWS executions: "
            + "; ".join(
                f"{key} {executions[key]['quantity']:g} @ {executions[key]['price']:g} "
                f"commission={executions[key]['commission']}"
                for key in sorted(required)
            )
        )
    return correct, rows


def spread_orders(s):
    return [
        (str(order.client_order_id), str(order.status).rsplit(".", 1)[-1])
        for order in s.cache.orders(instrument_id=s.model.InstrumentId.from_str(futures.SPREAD_ID))
    ]


def realized(s, symbol):
    return sorted(
        (str(p.id), str(p.realized_pnl)) for p in s.cache.positions(instrument_id=leg(s, symbol))
    )


def snapshot(s):
    """What a restart must not change: every leg fill and position, and the spread orders."""
    return {
        "spread orders": sorted(spread_orders(s)),
        **{
            f"{symbol} fills": sorted(
                (f.trade_id, f.strategy_id, f.quantity, f.price, f.commission)
                for f in node_fills(s.cache, leg(s, symbol))
            )
            for symbol in LEGS
        },
        **{f"{symbol} positions": leg_positions(s, symbol) for symbol in LEGS},
        **{f"{symbol} realized": realized(s, symbol) for symbol in LEGS},
    }


def after_restart(s):
    correct, rows = legs_match(s)
    # The cache also gets the combo orders of earlier runs, which the venue lists
    own = [CASE[key] for key in ("live", "order") if key in CASE]
    states = [(order_id, status) for order_id, status in spread_orders(s) if order_id in own]
    correct &= len(states) == len(own) and all(status == "FILLED" for _, status in states)
    rows.append(f"the node's spread orders of the case: {states}")
    CASE["snapshot"] = snapshot(s)
    if CASE["early"]:
        rows.append("not aimed: the order filled before the first node stopped")
        return None, "\n    ".join(rows)
    return correct, "\n    ".join(rows)


def unchanged(s):
    now = snapshot(s)
    changed = [
        f"{key}: {CASE['snapshot'][key]} became {value}"
        for key, value in now.items()
        if value != CASE["snapshot"][key]
    ]
    return not changed, "\n    ".join(changed) or "the fills, positions, and orders are the same"


def applied_live(s):
    """The legs of the first order, as the running node holds them."""
    state = orders.status(s, CASE["live"])
    correct, rows = legs_match(s)
    rows.insert(0, f"spread order {state}")
    return state == "FILLED" and correct, "\n    ".join(rows)


def buy_live(s):
    CASE["live"] = futures.buy_market(s, futures.SPREAD_ID)


def wait_for_fill_while_down():
    """Waits, with no node running, until TWS filled every spread order of the case."""
    count = CASE["orders"]
    CASE["early"] = any(
        len(futures.executions(symbol).keys() - CASE["case_start"]) >= count for symbol in LEGS
    )
    for symbol in LEGS:
        futures.wait_for_executions(symbol, CASE["case_start"], count=count, seconds=90)
    print(f"TWS filled the order at its set time, with no node running (early={CASE['early']})")


def restarts(number):
    return (
        futures.node_phase(
            number,
            (
                Step(
                    "start the node again",
                    "each leg holds TWS's fills with price and commission, for this strategy",
                    after_restart,
                    seconds=5,
                ),
            ),
            INSTRUMENTS,
            before=wait_for_fill_while_down,
        ),
        futures.node_phase(
            number,
            (Step("start it a second time", "nothing changes", unchanged, seconds=5),),
            INSTRUMENTS,
        ),
    )


def leave_resting():
    return Step(
        "submit a buy of 1 MES calendar spread that TWS releases 40 s later, and stop",
        "accepted, and TWS lists it",
        futures.held_for_later(CASE),
        futures.leave_for_later(CASE, futures.SPREAD_ID),
        seconds=4,
    )


def begin(count):
    def before():
        CASE.clear()
        CASE["orders"] = count
        CASE["case_start"] = {key for symbol in LEGS for key in futures.executions(symbol)}

    return before


def close_and_sell_far():
    """Closes both legs of the combo, then leaves the account short one far month."""
    futures.restore_start()
    other_client.place_mes("sell", "far")


def holds_far(s):
    """Whether a node that saw none of these trades holds what TWS holds."""
    correct, rows = True, []
    for symbol in LEGS:
        held, expected = node_position(s.cache, leg(s, symbol)), futures.position(symbol)
        correct &= held == expected
        rows.append(f"{symbol}: node position={held:g} TWS position={expected:g}")
        rows.append(f"  node positions (strategy, quantity, entry): {leg_positions(s, symbol)}")
    CASE["snapshot"] = snapshot(s)
    combos = len(spread_orders(s))
    rows.append(f"cached spread orders: {combos}")
    if not combos:
        rows.append("not aimed: a restart looks for missed leg fills only with a cached spread")
        return None, "\n    ".join(rows)
    return correct, "\n    ".join(rows)


def positions_unchanged(s):
    """Whether the leg positions, with entry price and realized PnL, survived the restart.

    The node may add orders and fills of the other client to its cache as history.
    """
    now = snapshot(s)
    changed = [
        f"{key}: {CASE['snapshot'][key]} became {value}"
        for key, value in now.items()
        if key.endswith(("positions", "realized")) and value != CASE["snapshot"][key]
    ]
    rows = changed or [f"{key}: {now[key]}" for key in now if key.endswith("realized")]
    return not changed, "\n    ".join(rows)


def leg_after_round_trip(name, number, trader_before) -> Case:
    """A leg position opened after a round trip that no start of the node saw."""
    buy = Step(
        "buy 1 MES calendar spread at market, on a cache of its own",
        "filled, and each leg holds its fill while the node runs",
        applied_live,
        buy_live,
    )
    start = Step(
        "start a node on an empty cache, after another client closed the legs and sold a far month",
        "the node holds TWS's positions, and the cache holds the spread order",
        holds_far,
        seconds=5,
    )
    again = Step(
        "start it a second time",
        "the positions, their entry price, and their realized PnL are the same",
        positions_unchanged,
        seconds=5,
    )
    phases = (
        futures.node_phase(trader_before, (buy,), INSTRUMENTS),
        futures.node_phase(number, (start,), INSTRUMENTS, before=close_and_sell_far),
        futures.node_phase(number, (again,), INSTRUMENTS),
    )
    return Case(name, phases, before=begin(1), after=futures.clean_up)


def case(name, number, count, first_steps) -> Case:
    earlier: Phase = futures.node_phase(number, first_steps, INSTRUMENTS)
    return Case(name, (earlier, *restarts(number)), before=begin(count), after=futures.clean_up)


SCENARIO = Scenario(
    question="Does a restarted node hold the real leg fills of a combo order that filled while it was down?",
    expected="each leg holds TWS's executions with price and commission, for the strategy, and a second restart changes nothing",
    places="MES calendar spreads of one contract a leg, at most two, traded back leg by leg",
    duration="about 10 minutes",
    needs="CME open, Docker for the cache database, and Rust to trade back",
    before=futures.start_up,
    after=futures.shut_down,
    cases=(
        case("filled_while_down", 11, 1, (leave_resting(),)),
        case(
            "live_leg_then_down",
            12,
            2,
            (
                Step(
                    "buy 1 MES calendar spread at market",
                    "filled, and each leg holds its fill while the node runs",
                    applied_live,
                    buy_live,
                ),
                leave_resting(),
            ),
        ),
        leg_after_round_trip("leg_after_round_trip", 13, 14),
    ),
)
