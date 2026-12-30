"""An order that TWS holds behind an order precaution is canceled and rejected with TWS's text.

With "Bypass Order Precautions for API Orders" off, TWS holds an MES order of an account without MES
market data (error 354). The API cannot change that setting, so a person does it before and after.
"""

from datetime import UTC, datetime, timedelta

import futures
import other_client
from runner import Case, Phase, Scenario, Step

# TWS's error 354
HELD_TEXT = "without having market data"
# How far below the last price the order rests
BELOW = 0.02
BAR_TYPE = f"{futures.NEAR_ID}-1-HOUR-MID-EXTERNAL"
ENDED = ("OrderRejected", "OrderCanceled", "OrderExpired", "OrderFilled")

SETTING = "Bypass Order Precautions for API Orders"
WHERE = "Global Configuration > API > Precautions in TWS"


def bypass_is_off():
    return f"{SETTING} Some(false)" in other_client.ibprobe("tws")


def prepare():
    if not bypass_is_off():
        raise SystemExit(f'Stopped before placing anything: untick "{SETTING}" in {WHERE}')
    futures.remember_start()


def restore():
    futures.restore_start()
    print(f'Tick "{SETTING}" again in {WHERE}', flush=True)


def request_price(s):
    s.history.clear()
    s.request_bars(
        s.model.BarType.from_str(BAR_TYPE),
        start=datetime.now(UTC) - timedelta(days=3),
        client_id=s.client,
    )


def priced(s):
    if not s.history:
        return None, "no MES bar downloaded"
    s.memo["price"] = s.history[-1].close.as_double()
    return True, f"last hourly mid {s.memo['price']:g}"


def place(s):
    instrument_id = s.model.InstrumentId.from_str(futures.NEAR_ID)
    instrument = s.cache.instrument(instrument_id)
    tick = instrument.price_increment.as_double()
    price = instrument.make_price(round(s.memo["price"] * (1 - BELOW) / tick) * tick)
    order = s.order_factory.limit(
        instrument_id,
        s.model.OrderSide.BUY,
        s.model.Quantity.from_int(1),
        price,
        s.model.TimeInForce.GTC,
    )
    s.memo["order"] = str(order.client_order_id)
    s.submit_order(order, client_id=s.client)


def order_of(s):
    return s.cache.order(s.model.ClientOrderId(s.memo["order"]))


def state(s):
    """The order's status, its terminal events, and how many open orders TWS lists for the node."""
    order = order_of(s)
    status = str(order.status).rsplit(".", 1)[-1]
    ends = [type(event).__name__ for event in order.events() if type(event).__name__ in ENDED]
    listed = len(futures.open_of_node())
    reasons = [event.reason for event in order.events() if type(event).__name__ == "OrderRejected"]
    evidence = f"status={status} terminal events={ends} TWS open orders={listed} reasons={reasons}"
    return status, ends, listed, reasons, evidence


def rejected(s):
    status, ends, listed, reasons, evidence = state(s)
    correct = (
        status == "REJECTED"
        and ends == ["OrderRejected"]
        and listed == 0
        and HELD_TEXT in str(reasons[0])
    )
    return correct, evidence


def end_if_open(s):
    if not order_of(s).is_closed:
        s.cancel_order(order_of(s).client_order_id, client_id=s.client)


def ended(s):
    _, ends, listed, _, evidence = state(s)
    return len(ends) == 1 and listed == 0, evidence


REJECTED_CASE = Case(
    "rejected",
    (
        Phase(
            (
                Step(
                    "read an MES price from hourly bars", "a bar", priced, request_price, seconds=15
                ),
                Step(
                    "place a BUY 1 MES limit 2% below the price",
                    "rejected with TWS's text, and TWS lists no order",
                    rejected,
                    place,
                    seconds=15,
                ),
                Step("cancel the order if it is still open", "ended once", ended, end_if_open),
            ),
            keep_orders=True,
            instruments=(futures.NEAR_ID,),
            quotes=False,
            trader="PROBE-021",
            warnings=True,
            bypass_risk=True,
        ),
    ),
)

SCENARIO = Scenario(
    question="Does an order that TWS holds behind a precaution end as rejected?",
    expected="rejected with TWS's text, and no order left in TWS",
    places="one MES limit buy of one contract, 2% below the market, which is canceled",
    duration="about 1 minute",
    needs="the bypass setting unticked in TWS, CME open, and no MES market data",
    before=prepare,
    after=restore,
    cases=(REJECTED_CASE,),
)
