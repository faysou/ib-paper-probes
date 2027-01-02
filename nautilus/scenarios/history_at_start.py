"""Every execution TWS lists and every position, after a node start on an empty cache and after a
restart on that cache.

The node configures EUR/USD only and places nothing, so the scenario needs no open market. Run it
after the other scenarios to check all their executions of the day. It asks TWS once for the
executions of `HISTORY_DAYS` days before today, 6 without it, or 0 for the current UTC day alone.
TWS can leave a request for earlier days without an end: the scenario then checks the current day.
"""

import math
import os
import uuid
from collections import Counter
from dataclasses import dataclass
from datetime import UTC, date, datetime, time, timedelta

import cache_store
import futures
import orders
import tws
from fills import compare, node_fills
from runner import Scenario, Step

# TWS takes at most 7 days, the current one included
DAYS = 6
TRADER = 31
# Reading the contracts of every execution takes longer than a start without them
CONNECT_SECONDS = 180

# Sentences of `docs/integrations/interactive_brokers.md` in the NautilusTrader checkout
UNLISTED_ORDER = (
    "A lookback longer than IB's completed-orders period can return fills of orders IB no longer "
    "lists, and reconciliation drops those fills for lack of an order report."
)
CURRENCY_POSITION = (
    "With `reconciliation_lookback_mins` set, fill reports read at startup cannot open or add to "
    "a forex position"
)
FROM_POSITION = (
    "If IB returns a position without matching order or fill history, the execution engine can "
    "adopt the position from the position report alone by creating its internal reconciliation "
    "fill."
)
FROM_ORDER = (
    "When IB counts a quantity as filled and lists no execution for it, reconciliation can infer "
    "a fill under a trade ID of its own."
)

# What TWS listed before the node started, and what the node held after its first start
LISTING = {}
FIRST = {}


@dataclass(frozen=True)
class Listing:
    """What TWS listed: executions, non-zero position rows, and permanent IDs of its orders."""

    day: date
    # Days before `day` that the executions reach, or 0 for `day` alone
    days: int
    executions: dict
    positions: tuple
    orders: frozenset


@dataclass(frozen=True)
class Contract:
    label: str
    contract_id: int | None
    security_type: str
    # Nautilus prices are IB's divided by this, as the adapter's guide says: "The adapter divides
    # every price IB reports for such a contract by the magnifier"
    magnifier: int = 1

    @property
    def key(self):
        return self.contract_id or self.label


@dataclass(frozen=True)
class Held:
    """A fill the node holds."""

    fill: object
    contract: Contract
    # Whether the order that holds the fill is one reconciliation made from a position
    reconciliation: bool = False


@dataclass(frozen=True)
class Node:
    fills: tuple
    # (contract, signed quantity) of each open position
    positions: tuple
    # Realized PnL by instrument ID
    realized: dict
    # Contract IDs of the instruments in the cache
    loaded: frozenset


@dataclass(frozen=True)
class Difference:
    reason: str
    contract: str
    detail: str
    # The guide's sentence that documents the difference, which then does not refute
    documented: str | None = None


def wanted_days():
    value = os.environ.get("HISTORY_DAYS", str(DAYS))
    if value not in map(str, range(DAYS + 1)):
        raise SystemExit(f"HISTORY_DAYS must be 0 to {DAYS}")
    return int(value)


def read_listing(days, today):
    """Reads TWS once for the executions of `days`, and for those of today when that has no end."""
    executions = tws.executions(days) if days else tws.executions()
    if executions is None:
        days, executions = 0, tws.executions()
    return Listing(
        day=today,
        days=days,
        executions=executions,
        positions=tuple(row for row in tws.position_rows() if row["quantity"]),
        orders=frozenset(tws.listed_orders()),
    )


def span(days):
    return f"the last {days} days and today" if days else "the current UTC day"


def lookback_mins(days, now):
    """Minutes back to the first minute of the UTC day `days` before today, or `None` for today
    alone, which a node without a lookback reads. An earlier start would add a day to the request.
    """
    if not days:
        return None
    start = datetime.combine(now.date() - timedelta(days=days), time(), UTC)
    return math.floor((now - start).total_seconds() / 60)


def nothing_listed():
    """Reads TWS before anything starts, and returns why no node start could show anything."""
    FIRST.clear()
    listing = LISTING["tws"] = read_listing(wanted_days(), datetime.now(UTC).date())
    kinds = Counter(row["security_type"] for row in listing.executions.values())
    clients = len({row["client_id"] for row in listing.executions.values()})
    print(
        f"TWS lists {len(listing.executions)} executions of {span(listing.days)} "
        f"{dict(kinds)} of {clients} clients, {len(listing.positions)} positions, "
        f"{len(listing.orders)} orders",
        flush=True,
    )
    if listing.executions:
        return None
    return f"TWS lists no execution of {span(listing.days)}, so no node starts"


def made_up(held):
    """Why the engine made up a fill that TWS lists no execution for, as (reason, sentence).

    `None` for a fill that has the mark of neither.
    """
    trade_id = held.fill.trade_id
    if held.reconciliation or trade_id.startswith("S-"):
        return "made up from a position report", FROM_POSITION
    try:
        inferred = uuid.UUID(trade_id).version == 5
    except ValueError:
        return None
    return ("made up from an order report", FROM_ORDER) if inferred else None


def label_of(execution):
    return f"{execution['local_symbol']} {execution['security_type']}"


def missing_reason(execution, listing, combo_orders, loaded):
    """Why the node may lack an execution, as (reason, sentence that documents it)."""
    kind = execution["security_type"]
    if kind == "BAG":
        reason = "combo's own execution not held"
    elif execution["perm_id"] in combo_orders:
        # The guide gives each leg of a combo a report of its own, listed order or not
        return "combo leg execution not held", None
    elif execution["commission"] is None:
        # IB sends no report for these, and the guide gives each an order of its own
        return "execution without a commission report (exercise, assignment, lapse) not held", None
    elif kind == "CASH":
        reason = "currency pair execution not held"
    else:
        reason = "execution not held"
    if listing.days and execution["perm_id"] not in listing.orders:
        return f"{reason}, IB no longer lists its order", UNLISTED_ORDER
    if kind != "BAG" and execution["contract_id"] not in loaded:
        reason = f"{reason}, contract not loaded"
    return reason, None


def fill_differences(listing, node):
    """Each execution the node should hold and lacks, holds twice, or holds with other values,
    and each fill that TWS lists no execution for.
    """
    magnifiers = {h.contract.contract_id: h.contract.magnifier for h in node.fills}
    # A combo's own execution, and any without a report, carry no commission
    expected = {
        key: {
            **row,
            "price": row["price"] / magnifiers.get(row["contract_id"], 1),
            "commission": row["commission"] or 0.0,
        }
        for key, row in listing.executions.items()
    }
    by_fill = {h.fill: h for h in node.fills}
    comparison = compare([h.fill for h in node.fills], expected, expected)
    combo_orders = {
        row["perm_id"] for row in listing.executions.values() if row["security_type"] == "BAG"
    }
    rows = []
    unapplied = set()
    for key in comparison.missing:
        execution = listing.executions[key]
        reason, documented = missing_reason(execution, listing, combo_orders, node.loaded)
        if documented:
            unapplied.add(key)
        detail = f"{key} {execution['quantity']:g} @ {execution['price']:g}"
        rows.append(Difference(reason, label_of(execution), detail, documented))
    for fill in comparison.unknown:
        held = by_fill[fill]
        reason, documented = made_up(held) or ("fill TWS does not list", None)
        rows.append(Difference(reason, held.contract.label, fill.describe(), documented))
    for key in comparison.twice:
        rows.append(Difference("execution held twice", label_of(listing.executions[key]), key))
    for key, fill, execution in comparison.differ:
        rows.append(
            Difference(
                "quantity, price, or commission differs",
                label_of(execution),
                f"{key}: node {fill.quantity:g} @ {fill.price:g} commission {fill.commission}, "
                f"expected {execution['quantity']:g} @ {execution['price']:g} commission "
                f"{execution['commission']:g}",
            )
        )
    for held in node.fills:
        execution_id = held.fill.trade_id
        if execution_id not in listing.executions:
            execution_id = execution_id.rpartition("-")[0]
        execution = listing.executions.get(execution_id)
        # TWS gives every combo on one exchange the same contract ID
        if (
            execution
            and execution["security_type"] != "BAG"
            and execution["contract_id"] != held.contract.contract_id
        ):
            rows.append(
                Difference(
                    "execution booked on another contract",
                    label_of(execution),
                    f"{execution_id} on {held.contract.label}",
                )
            )
    return rows, unapplied


def position_differences(listing, node, unapplied):
    """Each contract whose node positions do not add up to TWS's position.

    A currency pair has no position at TWS to compare with: its `CASH` rows are TWS's virtual
    positions, which the adapter does not report. Its node position is compared with the net of
    the executions that the node holds or lacks without a documented reason.
    """
    held = Counter()
    venue = Counter()
    labels = {}
    currencies = set()
    for contract, quantity in node.positions:
        held[contract.key] += quantity
        labels[contract.key] = contract.label
        if contract.security_type == "CASH":
            currencies.add(contract.key)
    for row in listing.positions:
        if row["security_type"] != "CASH":
            venue[row["contract_id"]] += row["quantity"]
            labels[row["contract_id"]] = f"{row['local_symbol']} {row['security_type']}"
    for key, row in listing.executions.items():
        if row["security_type"] == "CASH":
            currencies.add(row["contract_id"])
            labels[row["contract_id"]] = label_of(row)
            if key not in unapplied:
                venue[row["contract_id"]] += row["quantity"]
    rows = []
    for key in sorted(labels, key=labels.get):
        node_quantity, expected = held[key], venue[key]
        if abs(node_quantity - expected) <= 1e-9:
            continue
        detail = f"node {node_quantity:g}, TWS {expected:g}"
        if key not in currencies:
            rows.append(Difference("position differs from TWS", labels[key], detail))
            continue
        # With a lookback the guide lets the node open no forex position, not a wrong one
        documented = CURRENCY_POSITION if listing.days and not node_quantity else None
        reason = "currency pair position differs from the net of its executions"
        detail = f"node {node_quantity:g}, net of the listed executions {expected:g}"
        rows.append(Difference(reason, labels[key], detail, documented))
    return rows


def differences(listing, node):
    rows, unapplied = fill_differences(listing, node)
    return rows + position_differences(listing, node, unapplied)


def changes(before, after):
    """What a restart changed: fills, positions, and realized PnL."""

    def fills(node):
        return Counter((held.fill, held.contract.label) for held in node.fills)

    def positions(node):
        totals = Counter()
        for contract, quantity in node.positions:
            totals[contract.label] += quantity
        return totals

    rows = []
    for reason, gained in (
        ("fill gone after the restart", fills(before) - fills(after)),
        ("fill new after the restart", fills(after) - fills(before)),
    ):
        for (fill, label), count in gained.items():
            rows += [Difference(reason, label, fill.describe())] * count
    first, second = positions(before), positions(after)
    for label in sorted(first.keys() | second.keys()):
        if abs(first[label] - second[label]) > 1e-9:
            detail = f"{first[label]:g} before, {second[label]:g} after"
            rows.append(Difference("position changed over the restart", label, detail))
    for instrument_id in sorted(before.realized.keys() | after.realized.keys()):
        was, is_now = (node.realized.get(instrument_id, "none") for node in (before, after))
        if was != is_now:
            reason = "realized PnL changed over the restart"
            rows.append(Difference(reason, instrument_id, f"{was} before, {is_now} after"))
    return rows


def report(rows, examples=3):
    """Counts by reason and contract, with the guide's sentence of each documented reason."""
    groups = {}
    for row in rows:
        groups.setdefault((row.documented is not None, row.reason, row.documented), []).append(row)
    lines = []
    for (_, reason, documented), group in sorted(
        groups.items(), key=lambda item: (item[0][0], item[0][1])
    ):
        contracts = Counter(row.contract for row in group)
        counts = ", ".join(f"{contract}: {count}" for contract, count in sorted(contracts.items()))
        kind = "documented" if documented else "DIFFERENCE"
        lines.append(f"{kind}, {len(group)} x {reason} [{counts}]")
        if documented:
            lines.append(f'  guide: "{documented}"')
        lines += [f"  {row.contract}: {row.detail}" for row in group[:examples]]
    return lines


def contract_of(cache, instrument_id):
    instrument = cache.instrument(instrument_id)
    info = (instrument.info if instrument else None) or {}
    contract = info.get("contract")
    if not contract:
        return Contract(str(instrument_id), None, "")
    return Contract(
        f"{contract['localSymbol']} {contract['secType']}",
        int(contract["conId"]),
        contract["secType"],
        int(info.get("priceMagnifier") or 1),
    )


def snapshot(s):
    """What the node holds: fills, open positions, and realized PnL."""
    cache = s.cache
    instrument_ids = {
        str(item.instrument_id): item.instrument_id
        for item in [*cache.orders(), *cache.positions(), *cache.position_snapshots()]
    }
    held = []
    realized = {}
    for text, instrument_id in sorted(instrument_ids.items()):
        contract = contract_of(cache, instrument_id)
        for fill in node_fills(cache, instrument_id):
            # A combo leg fill has no order, and prints its client order ID as one
            order = cache.order(s.model.ClientOrderId(fill.order_id))
            tags = (order.tags if order else None) or []
            held.append(Held(fill, contract, "RECONCILIATION" in tags))
        pnl = s.portfolio.realized_pnl(instrument_id)
        if pnl is not None:
            realized[text] = str(pnl)
    return Node(
        fills=tuple(held),
        positions=tuple(
            (contract_of(cache, p.instrument_id), float(p.signed_qty))
            for p in cache.positions_open()
        ),
        realized=realized,
        loaded=frozenset(contract_of(cache, i.id).contract_id for i in cache.instruments()),
    )


def judge(node, before=None):
    """The verdict of one start: no difference but documented ones, and no change since `before`."""
    listing = LISTING["tws"]
    rows = differences(listing, node)
    if before:
        rows = changes(before, node) + rows
    refuting = sum(row.documented is None for row in rows)
    evidence = [
        f"listed executions={len(listing.executions)} node fills={len(node.fills)} "
        f"node open positions={len(node.positions)} TWS positions={len(listing.positions)} "
        f"differences={refuting} documented={len(rows) - refuting}"
    ] + report(rows)
    result = not refuting
    later = tws.executions().keys() - listing.executions.keys()
    if later or datetime.now(UTC).date() != listing.day:
        result = None
        evidence.append(f"TWS made {len(later)} executions during the run, or the UTC day ended")
    return result, "\n    ".join(evidence)


def first_start(s):
    FIRST["node"] = snapshot(s)
    return judge(FIRST["node"])


def restart(s):
    return judge(snapshot(s), FIRST["node"])


def phase(text, expected, check):
    return futures.node_phase(
        TRADER,
        (Step(text, expected, check, seconds=2),),
        (orders.INSTRUMENT,),
        lookback_mins=lambda: lookback_mins(LISTING["tws"].days, datetime.now(UTC)),
        connect_seconds=CONNECT_SECONDS,
    )


SCENARIO = Scenario(
    question="Does a node book each past execution exactly once, also of contracts it never loaded, across a restart?",
    expected="each execution TWS lists once, with price, quantity, and commission, and TWS's positions; the restart changes nothing",
    places="nothing",
    duration="about 1 minute",
    needs="executions at TWS of the current UTC day, or of earlier days with TWS ending that request, and Docker for the cache database",
    unobservable=nothing_listed,
    before=cache_store.start,
    after=cache_store.stop,
    phases=(
        phase(
            "start a node on an empty cache, and compare it with TWS",
            "each listed execution once, and TWS's positions",
            first_start,
        ),
        phase(
            "stop it, start it again on the same cache, and compare",
            "the same, with the same fills, positions, and realized PnL",
            restart,
        ),
    ),
)
