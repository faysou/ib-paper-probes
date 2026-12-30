"""MES: its contract months, the orders the node places, and the way back to the starting position.

MES needs no market data for a market order, and IB sends a position row for it, which it does not
send for a currency pair.
"""

import time
from datetime import UTC, date, datetime, timedelta

import cache_store
import orders
import other_client
import tws
from runner import EXEC_CLIENT_ID, STARTUP, Phase

QUARTERS = {3: "H", 6: "M", 9: "U", 12: "Z"}
# How long TWS keeps an order that a run leaves for later, on top of the node's startup time: long
# enough for that run to stop
RELEASED_AFTER = 40
# Orders placed at most to bring one MES month back to its starting position
RESTORE_ATTEMPTS = 5
# Positions of the MES months when the scenario started
STARTED = {}


def contract_months(today):
    """The two nearest MES months, which expire on a third Friday.

    Each is its local symbol at TWS and its instrument ID in the adapter, which spells the year
    with two digits.
    """
    months = []
    for year in (today.year, today.year + 1):
        for month, letter in QUARTERS.items():
            first = date(year, month, 1)
            expiry = first + timedelta(days=(4 - first.weekday()) % 7 + 14)
            if expiry >= today:
                months.append((f"MES{letter}{year % 10}", f"MES{letter}{year % 100:02}.CME"))
    return months[0], months[1]


(NEAR, NEAR_ID), (FAR, FAR_ID) = contract_months(datetime.now(UTC).date())
# Local symbol to instrument ID
INSTRUMENT_IDS = {NEAR: NEAR_ID, FAR: FAR_ID}
# Buys the near month and sells the far one
SPREAD_ID = f"(1){NEAR_ID.removesuffix('.CME')}___((1)){FAR_ID}"


def position(symbol):
    """What TWS holds of one MES month."""
    return sum(r["quantity"] for r in tws.position_rows() if r["local_symbol"] == symbol)


def open_of_node(client_id=EXEC_CLIENT_ID):
    return [o for o in tws.open_orders() if o["client_id"] == str(client_id)]


def executions(symbol):
    """Today's executions of one MES month, as {execution ID: execution}."""
    return {
        key: row
        for key, row in tws.executions().items()
        if row["local_symbol"] == symbol and row["security_type"] == "FUT"
    }


def remember_start():
    STARTED.update({symbol: position(symbol) for symbol in (NEAR, FAR)})
    print(f"MES positions at the start: {STARTED}")


def restore_start():
    """Trades each MES month back to its starting position, as the other client."""
    for month, symbol in (("near", NEAR), ("far", FAR)):
        # The far month is thin outside US hours, so a market order can fill in parts
        for _ in range(RESTORE_ATTEMPTS):
            excess = position(symbol) - STARTED[symbol]
            if not excess:
                break
            try:
                side = "sell" if excess > 0 else "buy"
                other_client.place_mes(side, month, int(abs(excess)))
            except RuntimeError as e:
                print(f"{symbol}: {e}; canceling what is left of it", flush=True)
                other_client.cancel_all()
    left = {symbol: position(symbol) for symbol in (NEAR, FAR)}
    print(f"MES positions at the end: {left}", flush=True)
    if left != STARTED:
        raise RuntimeError(f"The MES positions are not those of the start: {STARTED}")


def wait_for_executions(symbol, known, count=1, seconds=60):
    """Waits until TWS lists `count` executions of `symbol` beyond `known`, and returns them."""
    deadline = time.monotonic() + seconds
    while True:
        new = {key: row for key, row in executions(symbol).items() if key not in known}
        if len(new) >= count:
            return new
        if time.monotonic() > deadline:
            raise RuntimeError(f"TWS listed {len(new)} of {count} executions of {symbol}")
        time.sleep(0.3)


def time_condition(at):
    """The order tag with which TWS holds an order until `at`."""
    return (
        'IBOrderTags:{"conditions":[{"type":"time","isMore":true,"time":"'
        + at.strftime("%Y%m%d-%H:%M:%S")
        + '"}],"conditionsIgnoreRth":true}'
    )


def buy_market(s, instrument_id, quantity=1, at=None):
    """Submits a market buy, which TWS releases at `at` when given."""
    order = s.order_factory.market(
        s.model.InstrumentId.from_str(instrument_id),
        s.model.OrderSide.BUY,
        s.model.Quantity.from_int(quantity),
        s.model.TimeInForce.GTC,
        tags=[time_condition(at)] if at else None,
    )
    s.submit_order(order, client_id=s.client)
    return str(order.client_order_id)


def after(seconds):
    return datetime.now(UTC).replace(microsecond=0) + timedelta(seconds=seconds)


def sleep_until(at):
    time.sleep(max((at - datetime.now(UTC)).total_seconds(), 0))


def node_phase(number, steps, instruments, **changes):
    """A node whose cache outlives it: phases with one `number` share it."""
    return Phase(
        steps,
        keep_orders=True,
        instruments=instruments,
        quotes=False,
        cache=cache_store.port,
        trader=f"PROBE-{number:03d}",
        warnings=True,
        bypass_risk=True,
        **changes,
    )


def leave_for_later(memo, instrument_id, quantity=1):
    """An act that submits a buy which TWS releases later, noted in `memo` with its time."""

    def act(s):
        memo["at"] = after(RELEASED_AFTER + round(STARTUP["seconds"]))
        memo["order"] = buy_market(s, instrument_id, quantity, at=memo["at"])

    return act


def held_for_later(memo):
    def check(s):
        state = orders.status(s, memo["order"])
        listed = len(open_of_node())
        return state == "ACCEPTED" and listed == 1, f"status={state} TWS open orders={listed}"

    return check


def start_up():
    cache_store.start()
    remember_start()


def clean_up():
    """Cancels what a case left open at TWS, and trades its MES positions back."""
    left = open_of_node()
    if left:
        with tws.Tws(EXEC_CLIENT_ID) as owner:
            for order in left:
                owner.cancel_order(order["order_id"])
            time.sleep(3)
    restore_start()


def shut_down():
    try:
        restore_start()
    finally:
        cache_store.stop()
