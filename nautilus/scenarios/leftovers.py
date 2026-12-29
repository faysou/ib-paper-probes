"""What is open at TWS now. It places and cancels nothing."""

import tws
from runner import Scenario


def read():
    with tws.Tws() as reader:
        orders = reader.open_orders()
        positions = reader.positions()
    for order in orders:
        print(
            f"  open order {order['order_id']} of client {order['client_id']}: "
            f"{order['action']} {order['quantity']} {order['symbol']} {order['type']}"
        )
    fx = {key: qty for key, qty in positions.items() if key[1] == "CASH"}
    for (symbol, _, currency), qty in sorted(fx.items()):
        print(f"  FX position {symbol}.{currency} {qty:g}")
    result = not orders
    print("  expected: no open order of any client")
    print(
        f"  {'CONFIRMED' if result else 'REFUTED'}: open orders={len(orders)} positions={len(positions)}"
    )
    return result


SCENARIO = Scenario(
    question="Did earlier runs leave an order open?",
    expected="no open order of any API client or of TWS itself",
    places="nothing",
    duration="a few seconds",
    needs="none",
    read=read,
)
