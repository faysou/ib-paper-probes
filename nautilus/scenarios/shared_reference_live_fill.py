"""Another client fills an order that carries the client order ID of a working order of the node."""

import orders
import other_client
import tws
from runner import EXEC_CLIENT_ID, Phase, Scenario, Step

PLACED = {}


def clean_up():
    """Trades back what the run bought or sold, the node's flattening included."""
    bought = tws.net_executed("EUR", "USD") - PLACED["net"]
    if bought:
        other_client.place("sell" if bought > 0 else "buy")


def submit(s):
    s.memo["resting"] = orders.limit(s, s.model.OrderSide.BUY, orders.FAR)


def left_working(s):
    state = orders.status(s, s.memo["resting"])
    return state == "ACCEPTED", f"status={state}"


def fill_from_other_client(s):
    PLACED["filled"] = other_client.place("buy", order_ref=s.memo["resting"])


def untouched(s):
    order = orders.order(s, s.memo["resting"])
    state = orders.status(s, s.memo["resting"])
    filled = order.filled_qty.as_double()
    listed = sum(o["client_id"] == str(EXEC_CLIENT_ID) for o in tws.open_orders())
    other = [
        f"{o.client_order_id} {str(o.status).rsplit('.', 1)[-1]}"
        for o in s.cache.orders(instrument_id=orders.instrument_id(s.model))
        if str(o.venue_order_id) == f"PERM-{PLACED['filled'][0]}"
    ]
    evidence = (
        f"node order status={state} filled={filled:g} TWS open orders={listed}; "
        f"the other client's order in the node: {other or 'absent'}; "
        f"its status at TWS: {PLACED['filled'][1]}"
    )
    if PLACED["filled"][1] != "Filled":
        return None, evidence
    if state != "ACCEPTED" or filled or listed != 1:
        return False, evidence
    # A fill that the node shows nowhere did not reach it, so the run did not test the case
    return (True if other else None), evidence


SCENARIO = Scenario(
    question="Does a fill of another client's order that carries the reference of a node order leave that order alone?",
    expected="the node's order stays working and unfilled",
    places="a resting EUR/USD buy of 20,000 of the node and a market buy of 20,000 from client 926, sold back",
    duration="about 1 minute",
    needs="FX market open; rust-ibapi 6.3.0 gives the node no live fill of another client, so step 2 reads NOT OBSERVED",
    before=lambda: PLACED.update(net=tws.net_executed("EUR", "USD")),
    after=clean_up,
    phases=(
        Phase(
            (
                Step("submit a buy limit 2% below the market", "accepted", left_working, submit),
                Step(
                    "fill a market order of another client that carries the node order's ID as reference",
                    "the node's order stays working and unfilled",
                    untouched,
                    fill_from_other_client,
                ),
            )
        ),
    ),
)
