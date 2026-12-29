"""Runs one paper scenario of the NautilusTrader Interactive Brokers adapter.

A scenario is a head and a list of steps. Each step acts, waits, and checks one expected result.
"""

import importlib
import os
import re
import subprocess
import sys
import tempfile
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
    "leftovers",
)
VERDICTS = {True: "CONFIRMED", False: "REFUTED", None: "NOT OBSERVED"}
# Client IDs of the scenario node; the independent reader uses `tws.READER_CLIENT_ID`
DATA_CLIENT_ID = 948
EXEC_CLIENT_ID = 949
MASKED = "IB_PROBE_MASKED"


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


@dataclass(frozen=True)
class Scenario:
    question: str
    expected: str
    places: str
    duration: str
    needs: str
    phases: tuple = ()
    # A scenario that only reads TWS has no node
    read: Callable | None = None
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


def head(name, entry):
    steps = [step for phase in entry.phases for step in phase.steps]
    rows = [
        f"SCENARIO {name}",
        f"  question: {entry.question}",
        *(f"  step {number}: {step.text}" for number, step in enumerate(steps, 1)),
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


def run_masked(name):
    """Runs the scenario in a child process, so that the Rust logs pass through the mask too."""
    account = tws.account()
    if {"IBAPI_RECORDING_DIR", "IBAPI_RAW_CAPTURE_DIR"} & os.environ.keys():
        raise SystemExit("Unset the ibapi capture variables: captures hold the account code")
    command = [sys.executable, "-u", str(Path(__file__).resolve()), name]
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


def run(name):
    entry = scenario(name)
    print(head(name, entry))
    print(f"NautilusTrader checkout head {checkout_head()}, with the extension last built there")
    results = []
    if entry.read:
        results = [entry.read()]
    else:
        # Only a run needs the NautilusTrader extension, so listing the scenarios works without it
        import node

        with tws.Tws() as reader:
            before = reader.open_orders()
        if any(order["client_id"] == str(EXEC_CLIENT_ID) for order in before):
            raise SystemExit("Orders of an earlier scenario are open: run `leftovers` first")
        logs = tempfile.mkdtemp(prefix="nautilus-probe-") if entry.no_errors else None
        try:
            if entry.before:
                entry.before()
            for phase in entry.phases:
                results += node.run_phase(phase, logs)
                if results[-1] is None and phase is not entry.phases[-1]:
                    break
        finally:
            if entry.after:
                entry.after()
        results.append(node.final_check(EXEC_CLIENT_ID))
        if logs:
            results.append(node.log_check(logs))
    print(f"VERDICT: {VERDICTS[overall(results)]}")
    return 0


def main(argv):
    if len(argv) != 1 or argv[0] not in SCENARIOS:
        raise SystemExit(f"Usage: runner.py SCENARIO, one of {', '.join(SCENARIOS)}")
    if os.environ.get(MASKED) != "1":
        return run_masked(argv[0])
    return run(argv[0])


if __name__ == "__main__":
    # The scenario modules import this file as `runner`
    sys.modules["runner"] = sys.modules[__name__]
    sys.exit(main(sys.argv[1:]))
