"""The fills a node holds, compared with TWS's own executions.

A node fill is matched by its trade ID: the execution ID, or for a leg of a combo order the
execution ID with the leg's number behind a dash.
"""

from dataclasses import dataclass, replace


@dataclass(frozen=True)
class Fill:
    trade_id: str
    order_id: str
    strategy_id: str
    # Signed: positive for a buy
    quantity: float
    price: float
    commission: float | None

    def describe(self):
        side = "BUY" if self.quantity > 0 else "SELL"
        return f"{side} {abs(self.quantity):g} @ {self.price:g} {self.strategy_id} trade={self.trade_id}"


def fill_of(event):
    side = str(event.order_side).rsplit(".", 1)[-1]
    return Fill(
        trade_id=str(event.trade_id),
        order_id=str(event.client_order_id),
        strategy_id=str(event.strategy_id),
        quantity=event.last_qty.as_double() * (1 if side == "BUY" else -1),
        price=event.last_px.as_double(),
        commission=None if event.commission is None else event.commission.as_double(),
    )


def node_fills(cache, instrument_id):
    """Every fill the node holds for an instrument, on its orders and its positions.

    A combo leg fill has no order and shows on a position only, or on the snapshot of a position
    that closed and opened again.
    """
    found = {}
    for order in cache.orders(instrument_id=instrument_id):
        for event in order.events():
            if type(event).__name__ == "OrderFilled":
                fill = fill_of(event)
                found[fill.trade_id, fill.order_id] = fill
    # A fill that flips a position is split between two of them, so the parts add up to the fill.
    # A snapshot repeats the events of its position, which keep their event IDs
    parts = {}
    snapshots = [p for p in cache.position_snapshots() if p.instrument_id == instrument_id]
    for position in cache.positions(instrument_id=instrument_id) + snapshots:
        for event in position.events():
            fill = fill_of(event)
            parts.setdefault((fill.trade_id, fill.order_id), {})[str(event.event_id)] = fill
    for key, split in parts.items():
        if key not in found:
            found[key] = joined(list(split.values()))
    return list(found.values())


def joined(parts):
    """One fill of the parts that positions hold of it."""
    commissions = [part.commission for part in parts if part.commission is not None]
    return replace(
        parts[0],
        quantity=sum(part.quantity for part in parts),
        commission=sum(commissions) if commissions else None,
    )


def node_position(cache, instrument_id):
    """The signed quantity the node holds for an instrument, over every strategy."""
    return float(sum(p.signed_qty for p in cache.positions_open(instrument_id=instrument_id)))


def execution_of(fill, executions):
    """The execution ID that `fill` stands for, or `None` when TWS lists no such execution."""
    if fill.trade_id in executions:
        return fill.trade_id
    execution_id, _, leg = fill.trade_id.rpartition("-")
    return execution_id if leg.isdigit() and execution_id in executions else None


@dataclass(frozen=True)
class Comparison:
    # Execution IDs that TWS lists and the node lacks
    missing: list
    # Node fills that TWS lists no execution for, such as inferred and position fills
    unknown: list
    # Execution IDs that more than one node fill stands for
    twice: list
    # (execution ID, node fill, execution) where quantity, price, or commission differ
    differ: list

    def clean(self):
        return not (self.missing or self.unknown or self.twice or self.differ)

    def describe(self):
        rows = []
        if self.missing:
            rows.append(f"missing in the node: {', '.join(self.missing)}")
        if self.unknown:
            rows.append(f"fills TWS does not list: {'; '.join(f.describe() for f in self.unknown)}")
        if self.twice:
            rows.append(f"counted twice: {', '.join(self.twice)}")
        for execution_id, fill, execution in self.differ:
            rows.append(
                f"{execution_id} differs: node {fill.quantity:g} @ {fill.price:g} "
                f"commission {fill.commission}, TWS {execution['quantity']:g} @ "
                f"{execution['price']:g} commission {execution['commission']}"
            )
        return " | ".join(rows) or "every fill is one TWS execution"


def compare(fills, executions, required):
    """Compares node fills with TWS's executions, of which the node must hold those in `required`."""
    held = {}
    unknown = []
    differ = []
    for fill in fills:
        execution_id = execution_of(fill, executions)
        if execution_id is None:
            unknown.append(fill)
            continue
        held.setdefault(execution_id, []).append(fill)
        execution = executions[execution_id]
        commission = execution["commission"]
        if (
            abs(fill.quantity - execution["quantity"]) > 1e-9
            or abs(fill.price - execution["price"]) > 1e-9
            or (commission is not None and abs((fill.commission or 0) - commission) > 0.005)
        ):
            differ.append((execution_id, fill, execution))
    return Comparison(
        missing=sorted(set(required) - held.keys()),
        unknown=unknown,
        twice=sorted(key for key, rows in held.items() if len(rows) > 1),
        differ=differ,
    )
