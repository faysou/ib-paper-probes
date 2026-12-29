"""An order that TWS holds behind an order precaution: rejected by default, or kept on request.

A person turns "Bypass Order Precautions for API Orders" off, so that TWS holds an MES order of an
account without MES market data (error 354), and later discards or transmits a kept order.
"""

import os
import sys
import threading
from datetime import UTC, datetime, timedelta

import futures
import other_client
from runner import Case, Phase, Scenario, Step

# The execution client option that cancels a held order. It is on by default, and off keeps the order
CANCEL_OPTION = "cancel_precaution_held_orders"
# TWS's error 354
HELD_TEXT = "without having market data"
# How far below the last price the order rests
BELOW = 0.02
BAR_TYPE = f"{futures.NEAR_ID}-1-HOUR-MID-EXTERNAL"
ENDED = ("OrderRejected", "OrderCanceled", "OrderExpired", "OrderFilled")

UNTICK = 'In TWS open Global Configuration > API > Precautions, untick "Bypass Order Precautions for API Orders", and click Apply, then OK. Leave the size limits as they normally are. Then press Enter.'
LISTED = "Look at TWS. Is an MES order still listed, or a window open for one? Type y or n and press Enter. Do not answer a window."
DISCARD = "In TWS, find the held MES order (BUY 1) and discard it: cancel it there, or answer its window with No. Then press Enter."
TRANSMIT = "In TWS, find the held MES order (BUY 1) and transmit it by hand, confirming any window. It rests 2% below the market. Then press Enter."
RESTORE = 'In Global Configuration > API > Precautions, tick "Bypass Order Precautions for API Orders" again, click OK, close any window left, and press Enter.'


class Output:
    """Copies everything written to standard output, the node's log lines included."""

    def __init__(self):
        self.text = bytearray()
        self.saved = None

    def start(self):
        if self.saved is not None:
            return
        read, write = os.pipe()
        self.saved = os.dup(1)
        os.dup2(write, 1)
        os.close(write)

        def forward():
            while data := os.read(read, 65536):
                self.text.extend(data)
                os.write(self.saved, data)
            os.close(read)

        self.thread = threading.Thread(target=forward, daemon=True)
        self.thread.start()

    def stop(self):
        if self.saved is None:
            return
        sys.stdout.flush()
        os.dup2(self.saved, 1)
        self.thread.join(timeout=5)
        os.close(self.saved)
        self.saved = None

    def warnings(self, since):
        """The warning lines with TWS's text that were written from offset `since` on."""
        text = self.text[since:].decode(errors="replace")
        return [line for line in text.splitlines() if "[WARN]" in line and HELD_TEXT in line]


OUTPUT = Output()


def option_missing(config):
    """Whether the execution client config lacks the option that keeps a held order."""
    try:
        config(**{CANCEL_OPTION: False})
    except TypeError:
        return True
    return False


def adapter_config():
    from nautilus_trader.adapters import interactive_brokers as ib

    return ib.InteractiveBrokersExecutionClientConfig


def lacks_option_message():
    return (
        f"the installed adapter's execution client config has no option {CANCEL_OPTION!r}. Build "
        f"an adapter that has it, or set CANCEL_OPTION in {__file__.rsplit('/', 1)[-1]} to its name"
    )


def ask(prompt):
    print(f">>> {prompt}\a", flush=True)
    try:
        return input()
    except EOFError:
        raise SystemExit("The input ended: nothing more was done") from None


def bypass_is_off():
    return "Bypass Order Precautions for API Orders Some(false)" in other_client.ibprobe("tws")


def prepare():
    if option_missing(adapter_config()):
        raise SystemExit(f"Stopped before placing anything: {lacks_option_message()}")
    if not sys.stdin.isatty():
        raise SystemExit("A person has to act in TWS: run this in a terminal")
    futures.remember_start()
    for _ in range(3):
        ask(UNTICK)
        if bypass_is_off():
            return
    raise SystemExit("Bypass Order Precautions for API Orders is still ticked")


def restore():
    OUTPUT.stop()
    ask(RESTORE)
    if bypass_is_off():
        print("Bypass Order Precautions for API Orders is still unticked", flush=True)
    futures.restore_start()


def rehearse():
    print("REHEARSAL: nothing connects to TWS and no order is placed")
    if option_missing(adapter_config()):
        print(f"A real run stops here, before placing anything: {lacks_option_message()}")
    else:
        print(f"The installed adapter has the option {CANCEL_OPTION!r}")
    for prompt in (UNTICK, LISTED, DISCARD, TRANSMIT, RESTORE):
        ask(prompt)
    print("Rehearsal done: every prompt was shown")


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
    s.memo["since"] = len(OUTPUT.text)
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


def gone(s):
    answer = s.memo.get("answer", "")
    listed = len(futures.open_of_node())
    result = None if answer not in ("y", "n") else answer == "n" and listed == 0
    return result, f"you answered {answer!r}; TWS open orders={listed}"


def kept(s):
    status, ends, _, _, evidence = state(s)
    warnings = OUTPUT.warnings(s.memo["since"])
    return (
        status == "SUBMITTED" and not ends and len(warnings) == 1,
        f"{evidence} warnings with TWS's text={len(warnings)}",
    )


def discarded(s):
    status, ends, listed, _, evidence = state(s)
    return status in ("CANCELED", "REJECTED") and len(ends) == 1 and listed == 0, evidence


def working(s):
    status, ends, listed, _, evidence = state(s)
    return status == "ACCEPTED" and not ends and listed == 1, evidence


def end_if_open(s):
    if not order_of(s).is_closed:
        s.cancel_order(order_of(s).client_order_id, client_id=s.client)


def ended(s):
    status, ends, listed, _, evidence = state(s)
    return len(ends) == 1 and listed == 0, evidence


PRICE = Step("read an MES price from hourly bars", "a bar", priced, request_price, seconds=15)


def phase(number, steps, **changes):
    return Phase(
        (PRICE, *steps),
        keep_orders=True,
        instruments=(futures.NEAR_ID,),
        quotes=False,
        trader=f"PROBE-{number:03d}",
        warnings=True,
        bypass_risk=True,
        before=OUTPUT.start,
        **changes,
    )


REJECTED_CASE = Case(
    "rejected",
    (
        phase(
            21,
            (
                Step(
                    "place a BUY 1 MES limit 2% below the price, with the default config",
                    "rejected with TWS's text, and TWS lists no order",
                    rejected,
                    place,
                    seconds=15,
                ),
                Step(
                    "look at TWS",
                    "no MES order is left there",
                    gone,
                    prompt=LISTED,
                    seconds=1,
                ),
                Step("cancel the order if it is still open", "ended once", ended, end_if_open),
            ),
        ),
    ),
)
KEPT_CASE = Case(
    "kept",
    (
        phase(
            22,
            (
                Step(
                    "place the same order with the option that keeps it",
                    "SUBMITTED, with one warning that has TWS's text",
                    kept,
                    place,
                    seconds=45,
                ),
                Step(
                    "discard it in TWS",
                    "the order ends once, and TWS lists none",
                    discarded,
                    prompt=DISCARD,
                    seconds=15,
                ),
                Step(
                    "place it again",
                    "SUBMITTED, with one warning that has TWS's text",
                    kept,
                    place,
                    seconds=45,
                ),
                Step(
                    "transmit it in TWS by hand",
                    "accepted, and TWS lists it",
                    working,
                    prompt=TRANSMIT,
                    seconds=15,
                ),
                Step("cancel it", "ended once, and TWS lists none", ended, end_if_open),
            ),
            options=((CANCEL_OPTION, False),),
        ),
    ),
)

SCENARIO = Scenario(
    question="Does an order that TWS holds behind a precaution end as rejected, or stay when asked to?",
    expected="rejected with TWS's text by default; SUBMITTED with one warning when kept, until discarded or transmitted",
    places="up to three MES limit buys of one contract, 2% below the market, each discarded or canceled",
    duration="about 10 minutes with a person at TWS",
    needs="a person at TWS, CME open, no MES market data, and an adapter with the option; `--rehearse` shows the prompts",
    before=prepare,
    after=restore,
    rehearse=rehearse,
    cases=(REJECTED_CASE, KEPT_CASE),
)
