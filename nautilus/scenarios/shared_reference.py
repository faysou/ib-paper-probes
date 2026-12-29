"""Two orders of another client with one reference, one filled and one resting, met by a node start."""

import time

import orders
import other_client
import tws
from runner import Phase, Scenario, Step

# Unique per run, so that an earlier run's orders do not count
REFERENCE = f"shared-{time.time_ns()}"
# Far below any EUR/USD price, so the order rests without a quote to price it from
RESTING = "1.00"
PLACED = {}


def place():
    PLACED["net"] = tws.net_executed("EUR", "USD")
    PLACED["filled"] = other_client.place("buy", order_ref=REFERENCE)
    PLACED["resting"] = other_client.place("buy", order_ref=REFERENCE, limit=RESTING)


def clean_up():
    """Cancels the resting order and trades back what the run bought or sold."""
    other_client.cancel_all()
    bought = tws.net_executed("EUR", "USD") - PLACED["net"]
    if bought:
        other_client.place("sell" if bought > 0 else "buy")


def external(s):
    cached = {
        str(o.venue_order_id): o
        for o in s.cache.orders(instrument_id=orders.instrument_id(s.model))
    }
    found = [cached.get(f"PERM-{PLACED[key][0]}") for key in ("filled", "resting")]
    rows = [
        "absent"
        if o is None
        else f"{o.client_order_id} {str(o.status).rsplit('.', 1)[-1]} filled={o.filled_qty.as_double():g}"
        for o in found
    ]
    evidence = f"filled order: {rows[0]}; resting order: {rows[1]}"
    if None in found:
        return False, evidence
    filled, resting = found
    correct = (
        str(filled.client_order_id) != str(resting.client_order_id)
        and str(filled.status).endswith("FILLED")
        and filled.filled_qty.as_double() == orders.QUANTITY
        and str(resting.status).endswith("ACCEPTED")
        and resting.filled_qty.as_double() == 0
    )
    return correct, evidence


def position(s):
    held = sum(
        p.signed_qty for p in s.cache.positions_open(instrument_id=orders.instrument_id(s.model))
    )
    # TWS shows a virtual FX position that lags its fills, so the executions are the reference
    executed = tws.net_executed("EUR", "USD")
    return held == executed, f"node={held:g} net of today's executions={executed:g}"


SCENARIO = Scenario(
    question="Does a node start keep apart two orders of another client that carry one reference?",
    expected="two external orders, one filled and one working, the position of today's fills, and no ERROR",
    places="a EUR/USD market buy of 20,000 and a resting one at 1.00 from client 926, then cancelled and sold back",
    duration="about 1 minute",
    needs="FX market open",
    before=place,
    after=clean_up,
    no_errors=True,
    phases=(
        Phase(
            (
                Step(
                    "start a node, which reconciles with TWS",
                    "each order is its own external order",
                    external,
                    seconds=2,
                ),
                Step(
                    "compare the position with today's executions",
                    "the node holds what the executions add up to",
                    position,
                    seconds=2,
                ),
            ),
            # The orders stay with their client, which cancels them after the node stops
            keep_orders=True,
            all_orders=True,
        ),
    ),
)
