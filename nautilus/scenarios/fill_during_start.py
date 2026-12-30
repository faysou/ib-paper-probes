"""Fills that arrive while a node starts, each aimed between two of the node's startup reads.

The node connects through a relay that keeps back chosen requests until the fill is at TWS. It
changes only when a request reaches TWS, not what either side sends.
"""

import time
from datetime import timedelta

import futures
import orders
import other_client
import tws
from fills import compare, execution_of, node_fills, node_position
from relay import (
    ALL_OPEN_ORDERS,
    COMPLETED_END,
    COMPLETED_ORDERS,
    EXECUTION_END,
    EXECUTIONS,
    OPEN_ORDERS,
    POSITION_END,
    POSITIONS,
    Aim,
)
from runner import STARTUP, Case, Scenario, Step

# What the fill of the running case leaves behind
CASE = {}
LATER_READS = (EXECUTIONS, OPEN_ORDERS, ALL_OPEN_ORDERS, COMPLETED_ORDERS)
# Name: the aim, what it does, and whether a fill that TWS already had counts as a miss
POINTS = {
    "before_positions": (
        {"hold": (POSITIONS,)},
        "before the node reads positions",
        False,
    ),
    "after_positions": (
        {"hold": LATER_READS, "arm": (POSITION_END,)},
        "after the node read positions, before it reads executions and orders",
        True,
    ),
    "before_completed": (
        {"hold": (COMPLETED_ORDERS,), "wait": (EXECUTION_END,)},
        "after the node read executions, before it reads completed orders",
        True,
    ),
    "after_reads": (
        {"wait": (EXECUTION_END, COMPLETED_END)},
        "after the node's last startup read",
        True,
    ),
}
# The next node is to reach its startup reads this long before TWS releases the order, short of
# the longest hold
READS_BEFORE = 8


def known(*symbols):
    return {key for symbol in symbols for key in futures.executions(symbol)}


def new_executions(symbol):
    return {k: v for k, v in futures.executions(symbol).items() if k not in CASE["before_start"]}


def released_by_time(symbols):
    """Waits for the fill that TWS releases at the set time."""

    def action():
        CASE["early"] = any(new_executions(symbol) for symbol in symbols)
        CASE["filled"] = {}
        for symbol in symbols:
            CASE["filled"] |= futures.wait_for_executions(symbol, CASE["before_start"], seconds=20)

    return action


def traded_by_other_client():
    CASE["early"] = False
    other_client.place_mes("buy", "near")
    CASE["filled"] = futures.wait_for_executions(futures.NEAR, CASE["before_start"], seconds=10)


def eurusd_executions():
    return {
        key: row
        for key, row in tws.executions().items()
        if row["symbol"] == "EUR" and row["security_type"] == "CASH"
    }


def eurusd_released_by_time():
    def filled():
        return {k: v for k, v in eurusd_executions().items() if k not in CASE["before_start"]}

    CASE["early"] = bool(filled())
    futures.sleep_until(CASE["at"])
    for _ in range(40):
        CASE["filled"] = filled()
        if CASE["filled"]:
            return
        time.sleep(0.3)
    raise RuntimeError("TWS listed no EUR/USD execution")


def reads(relay):
    started = [f"+{seconds:.2f}s {text}" for seconds, text in relay.trace]
    return ", ".join(started) or "no read seen"


def aimed(s, strict):
    """Why the fill did not land where the case aims it, or `None` when it did."""
    relay = s.relay
    if relay.error:
        return relay.error
    if not relay.released or not CASE.get("filled"):
        return "the aim was not reached"
    if strict and CASE["early"]:
        return "TWS had the fill before the aim"
    return None


def order_state(s, order_id, expected_ids):
    """The order as the node holds it, and whether it holds exactly its fills."""
    order = s.cache.order(s.model.ClientOrderId(order_id))
    if order is None:
        return False, "node order absent"
    status = orders.status(s, order_id)
    trade_ids = sorted(str(trade_id) for trade_id in order.trade_ids)
    filled = order.filled_qty.as_double()
    quantity = order.quantity.as_double()
    correct = status == "FILLED" and filled == quantity and trade_ids == sorted(expected_ids)
    return correct, f"node order {status} filled={filled:g}/{quantity:g} trade ids={trade_ids}"


def judge(s, strict, symbols):
    """Compares positions, fills, and the filled order of the node with TWS."""
    rows = []
    correct = True
    for symbol in symbols:
        instrument = s.model.InstrumentId.from_str(futures.INSTRUMENT_IDS[symbol])
        executions = futures.executions(symbol)
        required = executions.keys() - CASE["case_start"]
        fills = node_fills(s.cache, instrument)
        comparison = compare(fills, executions, required)
        held, expected = node_position(s.cache, instrument), futures.position(symbol)
        correct &= comparison.clean() and held == expected
        rows.append(
            f"{symbol}: node position={held:g} TWS position={expected:g}; {comparison.describe()}"
        )
        positions = [
            (str(p.strategy_id), float(p.signed_qty))
            for p in s.cache.positions_open(instrument_id=instrument)
        ]
        of_case = [f.describe() for f in fills if execution_of(f, executions) in required]
        rows.append(f"  node positions: {positions}; fills of the case: {of_case}")
    if "order" in CASE:
        if len(symbols) > 1:
            # The spread order itself is filled by the execution of the combo, not of a leg
            order = s.cache.order(s.model.ClientOrderId(CASE["order"]))
            status = orders.status(s, CASE["order"]) if order else "absent"
            correct &= status == "FILLED"
            rows.append(f"node spread order {status}")
        else:
            order_correct, row = order_state(s, CASE["order"], list(CASE.get("filled", {})))
            correct &= order_correct
            rows.append(row)
    missed = aimed(s, strict)
    rows.append(f"startup reads: {reads(s.relay)}")
    if missed:
        rows.append(f"not aimed: {missed}")
    return (None if missed else correct), "\n    ".join(rows)


def judge_eurusd(s):
    instrument = s.model.InstrumentId.from_str(orders.INSTRUMENT)
    executions = eurusd_executions()
    comparison = compare(
        node_fills(s.cache, instrument), executions, executions.keys() - CASE["case_start"]
    )
    held, expected = node_position(s.cache, instrument), tws.net_executed("EUR", "USD")
    in_position = {
        str(trade_id)
        for position in s.cache.positions(instrument_id=instrument)
        for trade_id in position.trade_ids()
    }
    filled = list(CASE.get("filled", {}))
    order_correct, order_row = order_state(s, CASE["order"], filled)
    correct = (
        comparison.clean() and order_correct and held == expected and set(filled) <= in_position
    )
    rows = [
        f"EUR/USD: node position={held:g} net of today's executions={expected:g}; {comparison.describe()}",
        order_row,
        f"fill on a position of the node: {set(filled) <= in_position}",
        f"startup reads: {reads(s.relay)}",
    ]
    missed = aimed(s, False)
    if missed:
        rows.append(f"not aimed: {missed}")
    return (None if missed else correct), "\n    ".join(rows)


def filled_at_once(s):
    state = orders.status(s, CASE["opened"])
    return state == "FILLED", f"status={state}"


def open_one(s):
    CASE["opened"] = futures.buy_market(s, futures.NEAR_ID)


def wait_to_start():
    """Waits so that the next node reads just before TWS releases the order.

    A node takes as long to reach its startup reads as the one before it took to start.
    """
    futures.sleep_until(CASE["at"] - timedelta(seconds=READS_BEFORE + STARTUP["seconds"]))


def before_start(*symbols):
    def before():
        CASE["before_start"] = known(*symbols)
        if "at" in CASE:
            wait_to_start()

    return before


def start_step(where, check):
    return Step(
        f"start a node on the same cache; the fill arrives {where}",
        "the node's position, order quantity, and trade IDs are those of TWS, with no other fill",
        check,
        seconds=5,
    )


def begin():
    CASE.clear()
    CASE["case_start"] = known(futures.NEAR, futures.FAR)


def own_order(number, point):
    """An order of the node, left by an earlier run, that TWS releases during the next start."""
    aim, where, strict = POINTS[point]
    instruments = (futures.NEAR_ID,)
    earlier = futures.node_phase(
        number,
        (
            Step("buy 1 MES at market", "filled", filled_at_once, open_one),
            Step(
                "submit a buy of 1 MES that TWS releases 40 s later, and stop",
                "accepted, and TWS lists it",
                futures.held_for_later(CASE),
                futures.leave_for_later(CASE, futures.NEAR_ID),
                seconds=4,
            ),
        ),
        instruments,
    )
    start = futures.node_phase(
        number,
        (start_step(where, lambda s: judge(s, strict, (futures.NEAR,))),),
        instruments,
        aim=Aim(released_by_time((futures.NEAR,)), **aim),
        before=before_start(futures.NEAR),
    )
    return Case(f"node_{point}", (earlier, start), before=begin, after=futures.clean_up)


def other_order(number, point):
    """A market order of another client that trades during the start."""
    aim, where, strict = POINTS[point]

    def before():
        begin()
        # A position that the node reads, so that it has something to correct
        other_client.place_mes("buy", "near")

    start = futures.node_phase(
        number,
        (start_step(f"{where}, from another client", lambda s: judge(s, strict, (futures.NEAR,))),),
        (futures.NEAR_ID,),
        aim=Aim(traded_by_other_client, **aim),
        before=before_start(futures.NEAR),
    )
    return Case(f"other_{point}", (start,), before=before, after=futures.clean_up)


def combo_order(number, point):
    """A calendar spread order of the node that TWS releases during the next start."""
    aim, where, strict = POINTS[point]
    instruments = (futures.NEAR_ID, futures.FAR_ID, futures.SPREAD_ID)
    legs = (futures.NEAR, futures.FAR)
    earlier = futures.node_phase(
        number,
        (
            Step(
                "submit a buy of 1 MES calendar spread that TWS releases 40 s later, and stop",
                "accepted, and TWS lists it",
                futures.held_for_later(CASE),
                futures.leave_for_later(CASE, futures.SPREAD_ID),
                seconds=4,
            ),
        ),
        instruments,
    )
    start = futures.node_phase(
        number,
        (start_step(f"{where}, on a cached combo order", lambda s: judge(s, strict, legs)),),
        instruments,
        aim=Aim(released_by_time(legs), **aim),
        before=before_start(*legs),
    )
    return Case(f"combo_{point}", (earlier, start), before=begin, after=futures.clean_up)


def eurusd_lookback(number):
    """An order of the node in a currency pair, met by a start that has a lookback."""
    aim, where, _ = POINTS["before_positions"]

    def begin_fx():
        CASE.clear()
        CASE["case_start"] = set(eurusd_executions())

    def before():
        CASE["before_start"] = set(eurusd_executions())
        wait_to_start()

    def trade_back():
        futures.clean_up()
        bought = sum(
            row["quantity"]
            for key, row in eurusd_executions().items()
            if key not in CASE["case_start"]
        )
        if bought:
            other_client.place("sell" if bought > 0 else "buy")

    instruments = (orders.INSTRUMENT,)
    earlier = futures.node_phase(
        number,
        (
            Step(
                "submit a buy of 20,000 EUR/USD that TWS releases 40 s later, and stop",
                "accepted, and TWS lists it",
                futures.held_for_later(CASE),
                futures.leave_for_later(CASE, orders.INSTRUMENT, orders.QUANTITY),
                seconds=4,
            ),
        ),
        instruments,
    )
    start = futures.node_phase(
        number,
        (start_step(f"{where}, on a currency pair with a lookback of an hour", judge_eurusd),),
        instruments,
        aim=Aim(eurusd_released_by_time, **aim),
        before=before,
        lookback_mins=60,
    )
    return Case("eurusd_lookback", (earlier, start), before=begin_fx, after=trade_back)


SCENARIO = Scenario(
    question="Does a node that starts while a fill arrives hold that fill exactly once?",
    expected="position, order quantity, and trade IDs equal TWS's, with no fill TWS does not list",
    places="MES market orders of 1 to 2 contracts and one calendar spread, some with a time condition, and one EUR/USD buy of 20,000; all traded back",
    duration="about 15 minutes",
    needs="CME and FX open, Docker for the cache database, and Rust for the other client",
    before=futures.start_up,
    after=futures.shut_down,
    cases=(
        own_order(1, "before_positions"),
        own_order(2, "after_positions"),
        own_order(3, "before_completed"),
        own_order(4, "after_reads"),
        other_order(5, "before_positions"),
        other_order(6, "after_positions"),
        other_order(9, "before_completed"),
        combo_order(7, "before_positions"),
        eurusd_lookback(8),
    ),
)
