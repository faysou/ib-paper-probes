"""The orders of another client, placed through `ibprobe place` so that they stay at TWS."""

import os
import re
import subprocess
from pathlib import Path

PROBES = Path(__file__).resolve().parents[2] / "ibapi"
# A probe client ID, so `ibprobe cancel` cleans up what a stopped scenario leaves
CLIENT_ID = 926


def ibprobe(*args):
    run = subprocess.run(
        ["cargo", "run", "--locked", "--quiet", "--", *args],
        cwd=PROBES,
        env={"CARGO_BUILD_JOBS": "4", **os.environ},
        capture_output=True,
        text=True,
    )
    print(run.stdout, end="", flush=True)
    if run.returncode:
        raise RuntimeError(f"ibprobe {args[0]} failed: {run.stdout}{run.stderr}")
    return run.stdout


def place(side, order_ref=None, limit=None):
    """Places a EUR/USD order of 20,000 and returns its permanent ID and status."""
    args = ["place", "--client", str(CLIENT_ID)]
    args += ["--sell"] if side == "sell" else []
    args += ["--order-ref", order_ref] if order_ref else []
    args += ["--limit", limit] if limit else []
    placed = re.search(r"^PLACED .* perm=(\d+) status=(\w+)$", ibprobe(*args), re.MULTILINE)
    return int(placed[1]), placed[2]


def place_mes(side, month, quantity=1):
    """Trades MES of the `near` or `far` month at the market."""
    args = ["place", "--client", str(CLIENT_ID), "--mes", month, "--quantity", str(quantity)]
    args += ["--sell"] if side == "sell" else []
    output = ibprobe(*args)
    if not re.search(r"^PLACED .* status=Filled$", output, re.MULTILINE):
        raise RuntimeError(f"The MES order of client {CLIENT_ID} did not fill")


def cancel_all():
    ibprobe("cancel")
