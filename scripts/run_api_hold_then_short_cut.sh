#!/bin/bash
# The two runs that need a person, in order: the orders_api_hold probe, then a 2-minute network
# cut of the NautilusTrader tool.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
suite="$root/nautilus/outage/suite.sh"
rehearse=
case "${1:-}" in
    '') ;;
    --rehearse) rehearse=1 ;;
    *) echo "Usage: $0 [--rehearse]" >&2; exit 2 ;;
esac

# Reads lines until one is `$1`; stops the script when the input ends.
require_answer() {
    local reply
    while true; do
        printf '\a>>> %s Type %s and press Enter: ' "$2" "$1"
        IFS= read -r reply || exit 2
        [[ $reply != "$1" ]] || return 0
    done
}

probe() {
    (cd "$root/ibapi" && CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4} cargo "$@")
}

cat <<'PLAN'
This command takes about 20 minutes and runs two things:
  1. The orders_api_hold probe: TWS holds three AAPL orders, one at a time, and you act on each
     when asked. It first prints the TWS settings to change.
  2. A 2-minute network cut of the NautilusTrader tool: there is nothing to do. Wi-Fi turns off
     and on again by itself, and every remote session on this Mac drops.
Between the two you put the TWS settings back.
PLAN

echo "Building the probe."
probe build --locked --quiet
require_answer CUT "Allow the Wi-Fi cut of part 2."
if [[ -n $rehearse ]]; then
    "$suite" --validate short --confirm CUT
else
    "$suite" --preflight short --confirm CUT
fi

if ! probe run --locked --quiet -- run orders_api_hold ${rehearse:+--rehearse}; then
    echo "The probe did not end cleanly, so the network cut did not start." >&2
    echo "Read the output above. Then put the TWS settings back and run: python3 nautilus/run.py run outage-short" >&2
    exit 1
fi

require_answer DONE "Put the TWS settings back now (tick Bypass Order Precautions for API Orders, restore the Stocks Size Limit) and close every TWS window."
if [[ -n $rehearse ]]; then
    echo "REHEARSAL: a real run now starts: python3 nautilus/run.py run outage-short --confirm CUT"
    exit 0
fi
python3 "$root/nautilus/run.py" run outage-short --confirm CUT
echo "The probe's log is in ibapi/runs/, and the cut's summary.md is in nautilus/runs/."
