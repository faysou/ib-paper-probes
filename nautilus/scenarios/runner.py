"""Runs one paper scenario of the NautilusTrader Interactive Brokers adapter.

A scenario is a head and a list of steps. Each step acts, waits, and checks one expected result.
A scenario with cases runs each case on its own, and a case that stops early leaves the others.
"""

import importlib
import os
import re
import subprocess
import sys
import tempfile
import traceback
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

import tws

SCENARIOS = (
    "order_life",
    "bracket_accepted",
    "bracket_refused",
    "bracket_entry_filled",
    "bracket_strategy_cancel",
    "account_equity",
    "bars_history",
    "restart_recovery",
    "finished_while_disconnected",
    "shared_reference",
    "shared_reference_live_fill",
    "fill_during_start",
    "combo_fill_while_down",
    "new_instrument_fill",
    "history_at_start",
    "held_order",
    "startup_chains",
    "leftovers",
)
VERDICTS = {True: "CONFIRMED", False: "REFUTED", None: "NOT OBSERVED"}
# Client IDs of the scenario node; the independent reader uses `tws.READER_CLIENT_ID`
DATA_CLIENT_ID = 948
EXEC_CLIENT_ID = 949
MASKED = "IB_PROBE_MASKED"
# How long the last node took from its build to its strategy's start, as `seconds`
STARTUP = {}


@dataclass(frozen=True)
class Step:
    text: str
    expected: str
    check: Callable
    act: Callable | None = None
    seconds: float = 8


@dataclass(frozen=True)
class Phase:
    """One run of a node. A scenario needs two when it restarts the node or changes its config."""

    steps: tuple
    base_currency: bool = False
    keep_orders: bool = False
    claim_orders: bool = False
    # The execution client reads the open orders of every client, not only its own
    all_orders: bool = False
    # The execution client connects through a relay that steps can cut
    relay: bool = False
    instruments: tuple = ("EUR/USD.IDEALPRO",)
    # Returns the contract dictionaries that the node loads at its start
    contracts: Callable = tuple
    # How long the node's clients may take to connect, which includes loading instruments
    connect_seconds: int = 90
    quotes: bool = True
    # The port of the cache database, when the node keeps its cache across restarts
    cache: Callable | None = None
    trader: str = "PROBE-001"
    # Minutes, or a function that returns them when the node is built
    lookback_mins: int | Callable | None = None
    # Where in the node's startup a `relay.Aim` acts
    aim: object = None
    warnings: bool = False
    # Whether the node's risk engine passes orders, which MES market orders need: without market
    # data it has no price to check them against
    bypass_risk: bool = False
    # What runs before the node is built
    before: Callable | None = None


@dataclass(frozen=True)
class Case:
    name: str
    phases: tuple
    before: Callable | None = None
    after: Callable | None = None


@dataclass(frozen=True)
class Scenario:
    question: str
    expected: str
    places: str
    duration: str
    needs: str
    phases: tuple = ()
    cases: tuple = ()
    # A scenario that only reads TWS has no node
    read: Callable | None = None
    # Returns why there is nothing to observe, or `None`. It runs before anything starts
    unobservable: Callable | None = None
    # What runs before the first node starts, and after the last one stops
    before: Callable | None = None
    after: Callable | None = None
    # Whether an ERROR line in a node log refutes the scenario
    no_errors: bool = False


def scenario(name):
    return importlib.import_module(name).SCENARIO


def overall(results):
    if False in results:
        return False
    return True if results and all(results) else None


def cases(entry):
    return entry.cases or (Case("", entry.phases),)


def select(entry, names):
    """The cases that `names` pick, or all of them."""
    unknown = set(names) - {case.name for case in entry.cases}
    if unknown:
        known = ", ".join(case.name for case in entry.cases) or "none"
        raise SystemExit(f"No case {', '.join(sorted(unknown))}; the cases are: {known}")
    return tuple(case for case in cases(entry) if not names or case.name in names)


def head(name, entry):
    rows = [f"SCENARIO {name}", f"  question: {entry.question}"]
    for case in cases(entry):
        if case.name:
            rows.append(f"  case {case.name}:")
        steps = [step for phase in case.phases for step in phase.steps]
        rows += (f"  step {number}: {step.text}" for number, step in enumerate(steps, 1))
    rows += [
        f"  expected: {entry.expected}",
        f"  places: {entry.places}",
        f"  takes: {entry.duration}",
        f"  needs: {entry.needs}",
    ]
    return "\n".join(rows)


def checkout_head():
    checkout = os.environ.get("NAUTILUS_CHECKOUT")
    if not checkout:
        return "unknown"
    run = subprocess.run(
        ["git", "-C", checkout, "rev-parse", "--short=10", "HEAD"],
        capture_output=True,
        text=True,
    )
    return run.stdout.strip() or "unknown"


def mask(text, account):
    # Debug logs also print wire frames as byte lists
    forms = (
        (account, "DU***"),
        (", ".join(map(str, account.encode())), "68, 85, 42, 42, 42"),
        (account.encode().hex(), "44552a2a2a"),
    )
    for secret, masked in forms:
        text = text.replace(secret, masked)
    return re.sub(r"DU[0-9]+", "DU***", text)


def run_masked(argv):
    """Runs the scenario in a child process, so that the Rust logs pass through the mask too."""
    account = tws.account()
    if {"IBAPI_RECORDING_DIR", "IBAPI_RAW_CAPTURE_DIR"} & os.environ.keys():
        raise SystemExit("Unset the ibapi capture variables: captures hold the account code")
    command = [sys.executable, "-u", str(Path(__file__).resolve()), *argv]
    with subprocess.Popen(
        command,
        env={**os.environ, MASKED: "1"},
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    ) as child:
        for line in child.stdout:
            print(mask(line, account), end="", flush=True)
    return child.returncode


def run_case(case, node, logs):
    """Runs one case's phases and returns a result per step."""
    results = []
    if case.name:
        print(f"CASE {case.name}", flush=True)
    try:
        if case.before:
            case.before()
        for phase in case.phases:
            results += node.run_phase(phase, logs)
            if results[-1] is None and phase is not case.phases[-1]:
                break
    except Exception:
        if not case.name:
            raise
        print(f"CASE {case.name} stopped:\n{traceback.format_exc()}", flush=True)
        results.append(None)
    finally:
        if case.after:
            case.after()
    if case.name:
        print(f"CASE {case.name}: {VERDICTS[overall(results)]}", flush=True)
    return results


def run(name, arguments=()):
    entry = scenario(name)
    print(head(name, entry))
    print(f"NautilusTrader checkout head {checkout_head()}, with the extension last built there")
    results = []
    selected = ()
    if not entry.read:
        selected = select(entry, arguments)
    reason = entry.unobservable() if entry.unobservable else None
    if reason:
        print(f"{VERDICTS[None]}: {reason}")
        results = [None]
    elif entry.read:
        results = [entry.read()]
    else:
        # Only a run needs the NautilusTrader extension, so listing the scenarios works without it
        import node

        with tws.Tws() as reader:
            before = reader.open_orders()
        if any(order["client_id"] == str(EXEC_CLIENT_ID) for order in before):
            raise SystemExit("Orders of an earlier scenario are open: run `leftovers` first")
        print(f"Extension file of {node.extension_built()}")
        logs = tempfile.mkdtemp(prefix="nautilus-probe-") if entry.no_errors else None
        try:
            if entry.before:
                entry.before()
            for case in selected:
                results += run_case(case, node, logs)
        finally:
            if entry.after:
                entry.after()
        results.append(node.final_check(EXEC_CLIENT_ID))
        if logs:
            results.append(node.log_check(logs))
    print(f"VERDICT: {VERDICTS[overall(results)]}")
    return 0


def main(argv):
    if not argv or argv[0] not in SCENARIOS:
        raise SystemExit(f"Usage: runner.py SCENARIO [CASE...], one of {', '.join(SCENARIOS)}")
    name, arguments = argv[0], argv[1:]
    if os.environ.get(MASKED) != "1":
        return run_masked(argv)
    return run(name, arguments)


if __name__ == "__main__":
    # The scenario modules import this file as `runner`
    sys.modules["runner"] = sys.modules[__name__]
    sys.exit(main(sys.argv[1:]))
