"""The orders that scenario steps place, and the state they check.

Every price is a fraction away from the current quote, so a resting order stays far from the market.
"""

import tws

INSTRUMENT = "EUR/USD.IDEALPRO"
# The smallest EUR/USD order the scenarios need
QUANTITY = 20_000
FAR = 0.02
# A limit this far through the touch fills at once
THROUGH = 0.001
# TWS knows no such algorithm, so it refuses the order that carries the tag
REFUSED_TAGS = ['IBOrderTags:{"algoStrategy": "NoSuchAlgo"}']
ENDED = ("OrderRejected", "OrderCanceled", "OrderDenied", "OrderExpired", "OrderFilled")


def instrument_id(model):
    return model.InstrumentId.from_str(INSTRUMENT)


def quote(s):
    last = s.cache.quote(instrument_id(s.model))
    if last is None:
        raise RuntimeError(f"No quote for {INSTRUMENT}: is the FX market open?")
    return last.bid_price.as_double(), last.ask_price.as_double()


def price(s, value):
    instrument = s.cache.instrument(instrument_id(s.model))
    tick = instrument.price_increment.as_double()
    return instrument.make_price(round(value / tick) * tick)


def quantity(s, units=QUANTITY):
    return s.model.Quantity.from_int(units)


def limit(s, side, distance, tif=None):
    """Submits a limit `distance` behind the touch; a negative distance crosses it."""
    bid, ask = quote(s)
    buy = side == s.model.OrderSide.BUY
    value = bid * (1 - distance) if buy else ask * (1 + distance)
    order = s.order_factory.limit(
        instrument_id(s.model),
        side,
        quantity(s),
        price(s, value),
        tif or s.model.TimeInForce.GTC,
    )
    s.submit_order(order, client_id=s.client)
    return str(order.client_order_id)


def modify(s, order_id, distance):
    bid, _ = quote(s)
    s.modify_order(
        order(s, order_id).client_order_id, price=price(s, bid * (1 - distance)), client_id=s.client
    )


def cancel(s, order_id):
    s.cancel_order(s.model.ClientOrderId(order_id), client_id=s.client)


def bracket(s, refused=None, marketable=False):
    """Buys with a stop loss and a take profit; `refused` names the leg TWS must refuse."""
    bid, ask = quote(s)
    tags = {f"{refused}_tags": REFUSED_TAGS} if refused else {}
    legs = s.order_factory.bracket(
        instrument_id(s.model),
        s.model.OrderSide.BUY,
        quantity(s),
        entry_order_type=s.model.OrderType.LIMIT,
        entry_price=price(s, ask * (1 + THROUGH) if marketable else bid * (1 - FAR)),
        tp_price=price(s, bid * (1 + FAR)),
        sl_trigger_price=price(s, bid * (1 - 2 * FAR)),
        tp_post_only=False,
        tp_reduce_only=False,
        sl_reduce_only=False,
        **tags,
    )
    s.submit_order_list(legs, client_id=s.client)
    ids = [str(leg.client_order_id) for leg in legs]
    s.memo["bracket"] = dict(zip(("entry", "sl", "tp"), ids))
    return s.memo["bracket"]


def order(s, order_id):
    return s.cache.order(s.model.ClientOrderId(order_id))


def status(s, order_id):
    return str(order(s, order_id).status).rsplit(".", 1)[-1]


def position(s):
    """Signed quantity that this strategy holds."""
    return sum(
        p.signed_qty
        for p in s.cache.positions_open()
        if p.instrument_id == instrument_id(s.model) and p.strategy_id == s.strategy_id
    )


def tws_open(s=None):
    return len(tws.open_orders())


def ends(s, legs):
    """Returns how often each leg ended, as {leg: [terminal events]}."""
    return {
        leg: [event for event in s.events.get(order_id, []) if event in ENDED]
        for leg, order_id in legs.items()
    }


def describe(s, legs):
    return " ".join(f"{leg}={status(s, order_id)}" for leg, order_id in legs.items())


def all_closed(s, legs):
    """Every leg ended exactly once, and TWS lists no open order."""
    ended = ends(s, legs)
    once = all(len(events) == 1 for events in ended.values())
    closed = all(order(s, order_id).is_closed for order_id in legs.values())
    listed = tws_open()
    evidence = (
        f"{describe(s, legs)} terminal events={ {k: len(v) for k, v in ended.items()} } "
        f"TWS open orders={listed} position={position(s):g}"
    )
    return once and closed and listed == 0, evidence


def cancel_all(s):
    for open_order in s.cache.orders_open(strategy_id=s.strategy_id):
        s.cancel_order(open_order.client_order_id, client_id=s.client)


def flatten(s):
    held = position(s)
    if held:
        side = s.model.OrderSide.SELL if held > 0 else s.model.OrderSide.BUY
        bid, ask = quote(s)
        value = bid * (1 - THROUGH) if held > 0 else ask * (1 + THROUGH)
        offset = s.order_factory.limit(
            instrument_id(s.model),
            side,
            quantity(s, int(abs(held))),
            price(s, value),
            s.model.TimeInForce.GTC,
        )
        s.submit_order(offset, client_id=s.client)
