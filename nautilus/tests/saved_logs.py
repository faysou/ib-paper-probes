import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

OUTAGE = Path(__file__).resolve().parents[1] / "outage"
OBSERVER = OUTAGE.parent / ".build/bin/nt_outage_observer"


def require_observer():
    if not OBSERVER.exists():
        raise unittest.SkipTest("build the observer first: nautilus/build.sh")
    return OBSERVER


def suite_text():
    return "".join(
        path.read_text() for path in [OUTAGE / "suite.sh", *sorted(OUTAGE.glob("lib/*.sh"))]
    )


TRADE = "00001111.00000124.01.01"
REF = "O-20261208-104024-001-000-1"
STREAMS = "nautilus_interactive_brokers::data::streams::bars:"
UPDATES = "nautilus_interactive_brokers::execution::updates::notices:"
ENTRY = "O-20261208-095800-001-000-2"
EXIT = "O-20261208-095801-001-000-3"
SOLD = "00001111.00000124.03.01"
CUT = 1796724000  # 2026-12-08T10:00:00Z
FIRST = "o=1.1 h=1.2 l=1.0 c=1.1 v=0"
LATE = "o=1.1 h=1.3 l=1.0 c=1.3 v=0"
LATER = "o=1.1 h=1.4 l=1.0 c=1.4 v=0"


def stamp(seconds):
    hour, rest = divmod(36000 + seconds, 3600)
    minute, second = divmod(rest, 60)
    return f"2026-12-08T{hour:02}:{minute:02}:{second:02}Z"


def bar(seen, close, values=FIRST):
    return f"{stamp(seen)} BAR bars_1m {CUT + close} close=- {values}"


def history(*closes, values=None):
    values = values or {}
    return [
        f"{stamp(400)} HISTORY BAR bars_1m {CUT + close} {values.get(close, FIRST)}"
        for close in closes
    ] + [f"{stamp(400)} HISTORY BARS complete rows={len(closes)}"]


def warning(seen, close):
    return (
        f"{stamp(seen)} [WARN] OUTAGE-001.{STREAMS} IB X bar closing at "
        f"{CUT + close}000000000 was published before IB sent newer values for it; "
        "they follow as a correction"
    )


def replay(mode, marks, observer, node):
    with TemporaryDirectory() as path:
        directory = Path(path)
        (directory / "phase.log").write_text("".join(f"{stamp(at)} {name}\n" for at, name in marks))
        start = f"{stamp(-200)} START {mode} clients data=930 exec=931 check=933"
        (directory / "observer.log").write_text("\n".join([start, *observer]) + "\n")
        (directory / "node.log").write_text("\n".join(node) + "\n")
        run = subprocess.run(
            [require_observer(), "--replay-node-log", directory],
            capture_output=True,
            check=True,
            text=True,
            timeout=5,
        )
    return {
        question: (status, evidence)
        for _, question, status, evidence in (
            line.split("\t", 3) for line in run.stdout.splitlines() if line.startswith("VERDICT\t")
        )
    }


CUT_MARKS = ((0, "CUT"), (120, "RESTORE"))


def published(at, trade, quantity, price, fee, ref=REF, kind="PROBE"):
    return [
        f"{stamp(at)} FILL adapter tag=cut-fill-entry execution={trade} fee={fee} USD",
        f"{stamp(at)} FILL {kind} execution={trade} executed={stamp(60)} source=recovery "
        f"price={price} fee={fee} USD quantity={quantity} ref={ref}",
    ]


def listed(at, trade, quantity, price, fee, ref=REF, side="BUY"):
    return (
        f"{stamp(at)} FILL LISTED execution={trade} quantity={quantity} "
        f"price={price} fee={fee} side={side} ref={ref}"
    )


def node_frames(trade, price, fee):
    return [
        f"{stamp(122)} WIRE EXEC conn=1 rx=1 type=ExecutionData exec_id={trade} price={price}",
        f"{stamp(123)} WIRE EXEC conn=1 rx=2 type=CommissionReport exec_id={trade} fee={fee}",
    ]


def cut_fill(observer, node):
    link = f"{stamp(121)} [DEBUG] OUTAGE-001.{UPDATES} Received IB order notice: [1102]"
    return replay(
        "Cut",
        (*CUT_MARKS, (-10, "FILL_ARM")),
        [*observer, f"{stamp(200)} FILL PROBE EUR cash restored=true"],
        [link, *node],
    )


def duplicate_dropped(at):
    return (
        f"{stamp(at)} [WARN] OUTAGE-001.nautilus_execution::engine: "
        f"Duplicate fill: {REF} trade_id={TRADE} already applied, skipping"
    )


BEFORE = "EUR:-100.00,USD:50000.00"
AFTER = "EUR:-100.00,USD:49994.00"
RESTART_MARKS = ((0, "PORT_DOWN"), (10, "PORT_UP"))


def cash(at, balances, complete="true", reports="true"):
    return (
        f"{stamp(at)} ACCOUNT cash complete={complete} reports_cash={reports} balances={balances}"
    )


def ledger(at, balances):
    return f"{stamp(at)} LEDGER IB cash={balances}"


def reconnected(at):
    return (
        f"{stamp(at)} [INFO] OUTAGE-001.ibapi::transport::r#async: "
        "Successfully reconnected to TWS/Gateway"
    )


def restored_link(at):
    return f"{stamp(at)} [DEBUG] OUTAGE-001.{UPDATES} Received IB order notice: [1102]"


def read_both(at, balances):
    return [ledger(at, balances), cash(at, balances)]


def filled(at):
    return f"{stamp(at + 1)} FILL PROBE execution={TRADE} executed={stamp(at)} ref={REF}"


def equity(at, balances, total, positions="AAPL.NASDAQ:10:USD", unpriced="AAPL.NASDAQ"):
    return (
        f"{stamp(at)} EQUITY balances={balances} accrued=USD:20.00 equity={total} "
        f"positions={positions} unpriced={unpriced}"
    )


def suite_function(name):
    suite = suite_text()
    body = suite.split(f"\n{name}() {{", 1)[1].split("\n}\n", 1)[0]
    return f"{name}() {{{body}\n}}\n"
