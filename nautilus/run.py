#!/usr/bin/env python3
"""Lists the NautilusTrader probes and runs one by name.

Paper scenarios run with the Python environment of `NAUTILUS_CHECKOUT`. Outage probes run the
observer that `build.sh` builds from it.
"""

import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "scenarios"))

import runner  # noqa: E402
from runner import Scenario  # noqa: E402

RESTING = "EUR/USD buys of 20,000 resting 20% below the market, canceled by the run"
CUT_STEPS = "rest an order, cut Wi-Fi, restore it, then compare the node with TWS"
OUTAGE = {
    "dry": Scenario(
        question="Do the streams and paper orders work before any cut?",
        expected="bars, quotes, and depth arrive, and both shutdown cancels are confirmed",
        places=RESTING,
        duration="about 2 minutes (5 with FILL_DURING_CUT=1)",
        needs="FX market open",
    ),
    "short": Scenario(
        question="What does the adapter keep and recover across a 2-minute cut?",
        expected="streams resume and orders match TWS",
        places=RESTING,
        duration="7 to 9 minutes",
        needs="network cut (macOS, Wi-Fi only)",
    ),
    "long": Scenario(
        question="The same across a 6-minute cut",
        expected="streams resume and orders match TWS",
        places=RESTING,
        duration="11 to 13 minutes",
        needs="network cut (macOS, Wi-Fi only)",
    ),
    "long20": Scenario(
        question="The same across a 20-minute cut",
        expected="streams resume and orders match TWS",
        places=RESTING,
        duration="37 to 39 minutes",
        needs="network cut (macOS, Wi-Fi only)",
    ),
    "cuts-long": Scenario(
        question="The 6-minute and 20-minute cuts in one run",
        expected="streams resume and orders match TWS",
        places=RESTING,
        duration="about 52 minutes",
        needs="network cut (macOS, Wi-Fi only)",
    ),
    "restart": Scenario(
        question="What does the adapter recover after a TWS restart?",
        expected="the API session returns and orders, cash, and equity match TWS",
        places=RESTING,
        duration="about 12 minutes plus the restart",
        needs="TWS restart, done by you when asked",
    ),
    "restart-short": Scenario(
        question="A TWS restart, then a 2-minute cut",
        expected="both recover",
        places=RESTING,
        duration="about 23 minutes plus the restart",
        needs="TWS restart and network cut",
    ),
    "all": Scenario(
        question="The restart and all three cuts",
        expected="each phase recovers",
        places=RESTING,
        duration="about 86 minutes plus the restart",
        needs="TWS restart and network cut",
    ),
    "listings": Scenario(
        question="How do open-order listings behave while TWS has lost its server?",
        expected="each listing ends, before or after the link returns",
        places="nothing",
        duration="about 9 minutes",
        needs="network cut (macOS, Wi-Fi only)",
    ),
}


def list_probes():
    heads = [(name, runner.scenario(name)) for name in runner.SCENARIOS]
    heads += [(f"outage-{name}", head) for name, head in OUTAGE.items()]
    for name, head in heads:
        print(f"{name}\n  {head.question}")
        print(f"  needs: {head.needs}; takes: {head.duration}; places: {head.places}")


def outage_verdict(summary):
    """One verdict for the table of checks that the outage suite writes."""
    rows = [
        [cell.strip() for cell in line.split("|")[1:-1]]
        for line in summary.splitlines()
        if line.startswith("| ") and not line.startswith(("| Phase", "| ---"))
    ]
    checks = [row[2] for row in rows if len(row) >= 3 and row[1] != "Leftover orders"]
    leftovers = [row[2] for row in rows if len(row) >= 3 and row[1] == "Leftover orders"]
    if "FAIL" in checks:
        return "REFUTED"
    open_questions = {"INCONCLUSIVE", "HELD"} & set(checks)
    confirmed = "PASS" in checks and all(leftover == "none" for leftover in leftovers)
    if confirmed and not open_questions and "\nStopped:" not in summary:
        return "CONFIRMED"
    return "NOT OBSERVED"


def outage_seen(run_dir):
    """Whether each outage phase of a run cut the network or closed the API port."""
    markers = [
        (run_dir / phase / "phase.log").read_text().split()
        for phase in ("restart", "short", "long", "long20")
        if (run_dir / phase / "phase.log").exists()
    ]
    return bool(markers) and all({"CUT", "PORT_DOWN"} & set(marks) for marks in markers)


def run_outage(mode, arguments):
    head = OUTAGE[mode]
    print(f"PROBE outage-{mode}\n  question: {head.question}\n  expected: {head.expected}")
    print(f"  places: {head.places}\n  takes: {head.duration}\n  needs: {head.needs}", flush=True)
    runs = Path(os.environ.get("NT_OUTAGE_RUNS_DIR", HERE / "runs"))
    before = set(runs.glob("nt-*"))
    status = subprocess.run(
        [HERE / "outage/suite.sh", mode, *arguments],
        env={**os.environ, "NT_OUTAGE_RUNS_DIR": str(runs)},
    ).returncode
    summaries = [path / "summary.md" for path in sorted(set(runs.glob("nt-*")) - before)]
    if mode == "listings" or not summaries or not summaries[-1].exists():
        return status
    verdict = outage_verdict(summaries[-1].read_text())
    # A rehearsal or a skipped restart passes its other checks without answering the question
    if verdict == "CONFIRMED" and mode != "dry" and not outage_seen(summaries[-1].parent):
        print("No cut and no TWS restart happened in this run.")
        verdict = "NOT OBSERVED"
    print(f"VERDICT: {verdict}")
    return status


def run_scenario(name, arguments):
    checkout = os.environ.get("NAUTILUS_CHECKOUT")
    if not checkout:
        raise SystemExit(
            "Set NAUTILUS_CHECKOUT to a NautilusTrader checkout with a built extension"
        )
    python = Path(checkout) / "python/.venv/bin/python"
    if not python.exists():
        raise SystemExit("No python/.venv in the checkout: run `make build-debug` there")
    return subprocess.run([python, HERE / "scenarios/runner.py", name, *arguments]).returncode


def main(argv):
    if argv == ["list"]:
        list_probes()
        return 0
    if len(argv) >= 2 and argv[0] == "run":
        name, arguments = argv[1], argv[2:]
        if name in runner.SCENARIOS:
            return run_scenario(name, arguments)
        mode = name.removeprefix("outage-")
        if name.startswith("outage-") and mode in OUTAGE:
            return run_outage(mode, arguments)
    raise SystemExit(
        "Usage: run.py list | run.py run SCENARIO [CASE...|--rehearse] | "
        "run.py run outage-MODE [--confirm CUT,RESTART]"
    )


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
