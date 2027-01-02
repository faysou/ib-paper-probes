#!/bin/bash
# shellcheck source-path=SCRIPTDIR
set +x
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
observer="$here/../.build/bin/nt_outage_observer"
mode=${1:-all}
if [[ $mode == --help ]]; then
    echo "Usage: $0 [--validate | --preflight] [MODE] [--confirm CUT,RESTART]"
    echo "MODE: all, dry, short, long, long20, cuts-long, restart, restart-short, listings"
    echo "--preflight also checks the account, TWS, the observer, and Wi-Fi, then stops."
    echo "--confirm names the confirmations the mode needs, so the suite does not prompt for them."
    echo "FILL_RACE=1 enables three fill probes and a separate sampler for one real TWS cut."
    exit 0
fi
validate=0
preflight=0
if [[ $mode == --validate || $mode == --preflight ]]; then
    if [[ $mode == --validate ]]; then validate=1; else preflight=1; fi
    shift
    mode=${1:-all}
fi
confirm=
if [[ ${2:-} == --confirm ]]; then
    if [[ $# -ne 3 || -z $3 ]]; then
        echo "--confirm takes one list: CUT, RESTART, or CUT,RESTART." >&2
        exit 2
    fi
    confirm=$3
    set -- "$1"
fi
wifi=${WIFI:-auto}
fill_during_cut=${FILL_DURING_CUT:-0}
fill_race=${FILL_RACE:-0}
short_cut=${SHORT_CUT_SECS:-120}
port=7497
export IB_PORT="$port"
warmup=75
cut_tail=240
long20_tail=900
settle_secs=60
stop_secs=7
history_attempts=3
history_farm_wait_secs=30
history_page_wait_secs=35
history_arm_secs=$((history_attempts * (history_farm_wait_secs + history_page_wait_secs)))
history_tail_secs=90
reopen_expected_secs=120
reopen_wait_secs=600
session_wait_secs=180
pid=
redactor_pid=
wifi_needs_restore=0
wifi_device=
phase_dir=
failure=

case "$mode" in
    all|dry|short|long|long20|cuts-long|restart|restart-short|listings) ;;
    *) echo "Usage: $0 [all|dry|short|long|long20|cuts-long|restart|restart-short|listings]" >&2; exit 2 ;;
esac
if [[ $# -gt 1 || ( $wifi != auto && $wifi != echo ) ]]; then
    echo "Use one mode and set WIFI to auto or echo." >&2
    exit 2
fi
if [[ $short_cut != 120 && ( $wifi != echo || $mode != short || $short_cut != 10 ) ]]; then
    echo "SHORT_CUT_SECS=10 is only available for WIFI=echo short." >&2
    exit 2
fi
if [[ $mode == dry || $mode == restart ]]; then
    wifi='echo'
fi
if [[ $mode == listings && $wifi != auto ]]; then
    echo "listings requires a real paper TWS cut." >&2
    exit 2
fi
need_cut=0
need_restart=0
case "$mode" in
    all|short|long|long20|cuts-long|restart-short|listings)
        if [[ $wifi == auto ]]; then need_cut=1; fi ;;
esac
if [[ ( $mode == all || $mode == restart || $mode == restart-short ) && ${SKIP_RESTART:-0} != 1 ]]; then
    need_restart=1
fi
needed=
if (( need_cut )); then needed=CUT; fi
if (( need_restart )); then needed=${needed:+$needed,}RESTART; fi
if [[ -n $confirm && $confirm != "$needed" ]]; then
    echo "--confirm must name exactly what this mode needs: ${needed:-nothing}." >&2
    exit 2
fi
case "$fill_during_cut" in
    0) ;;
    1)
        if ! [[ $mode == dry ||
                ( $wifi == auto && $mode =~ ^(short|long|long20|restart-short|all)$ ) ]]; then
            echo "FILL_DURING_CUT=1 requires dry, or a real cut: all, short, long, long20, or restart-short." >&2
            exit 2
        fi ;;
    *) echo "FILL_DURING_CUT must be 0 or 1." >&2; exit 2 ;;
esac
case "$fill_race" in
    0) ;;
    1)
        if [[ $wifi != auto || ! $mode =~ ^(short|long|long20)$ ]]; then
            echo "FILL_RACE=1 requires one real paper TWS cut: short, long, or long20." >&2
            exit 2
        fi
        fill_during_cut=1
        ;;
    *) echo "FILL_RACE must be 0 or 1." >&2; exit 2 ;;
esac
if (( validate )); then
    if (( need_cut )); then
        command -v python3 >/dev/null || {
            echo "TWS cut tracing requires python3." >&2
            exit 2
        }
    fi
    printf 'Arguments valid. mode=%s port=%s operator_cut=%s operator_restart=%s\n'         "$mode" "$port" "$need_cut" "$need_restart"
    if [[ -n $confirm ]]; then printf 'confirmed on the command line: %s\n' "$confirm"; fi
    if (( fill_during_cut )); then printf 'fill_during_cut=1\n'; fi
    if (( fill_race )); then
        test -r "$here/fill_race.py" || { echo "Missing $here/fill_race.py." >&2; exit 2; }
        printf 'fill_race=1 entry_orders=3 executions_client=935 completed_orders_client=936\n'
    fi
    exit 0
fi

require_operator() {
    local token=$1 detail=$2 reply
    if [[ ! -t 0 ]]; then
        echo "An interactive operator must confirm this action: $detail." >&2
        exit 2
    fi
    if [[ -n $confirm ]]; then
        printf '%s: %s confirmed on the command line.\n' "$detail" "$token" >&2
        return
    fi
    printf '%s. Type %s to confirm: ' "$detail" "$token" >&2
    if ! IFS= read -r reply || [[ $reply != "$token" ]]; then
        echo 'Operator declined the action.' >&2
        exit 2
    fi
}
cut_confirmed=0
restart_confirmed=0
if (( need_cut )); then
    require_operator CUT "Allow the selected Wi-Fi cuts"
    cut_confirmed=1
fi
if (( need_restart )); then
    require_operator RESTART "Allow the manual paper TWS restart step"
    restart_confirmed=1
fi

if [[ ! ${TWS_ACCOUNT:-} =~ ^DU[0-9]+$ ]]; then
    echo "Set TWS_ACCOUNT to the paper account code before running the suite." >&2
    exit 2
fi
if ! nc -z -G 1 127.0.0.1 "$port" >/dev/null 2>&1; then
    echo "Paper TWS is not listening on 127.0.0.1:$port." >&2
    exit 2
fi
if [[ $mode != listings && ! -x $observer ]]; then
    echo "Observer binary missing. Run $here/../build.sh." >&2
    exit 2
fi
if [[ $wifi == auto ]]; then
    wifi_device=$(networksetup -listallhardwareports | awk '
        /^Hardware Port: (Wi-Fi|AirPort)$/ { wifi = 1; next }
        wifi && /^Device: / { print $2; exit }
    ')
    if [[ -z $wifi_device ]] || ! grep -q ': On$' < <(networksetup -getairportpower "$wifi_device"); then
        echo "Turn Wi-Fi on before running a cut." >&2
        exit 2
    fi
fi

if (( preflight )); then
    echo "Preflight passed. mode=$mode"
    exit 0
fi

runs_dir=${NT_OUTAGE_RUNS_DIR:-"$here/../runs"}
run_dir="$runs_dir/nt-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$runs_dir"
mkdir "$run_dir"
run_dir=$(cd "$run_dir" && pwd)
phases=()
caffeinate -i -w "$$" &

# shellcheck source=lib/redact.sh
. "$here/lib/redact.sh"
# shellcheck source=lib/wifi.sh
. "$here/lib/wifi.sh"
# shellcheck source=lib/observer.sh
. "$here/lib/observer.sh"
# shellcheck source=lib/probes.sh
. "$here/lib/probes.sh"
# shellcheck source=lib/phases.sh
. "$here/lib/phases.sh"
# shellcheck source=lib/listings.sh
. "$here/lib/listings.sh"
# shellcheck source=lib/cut.sh
. "$here/lib/cut.sh"
# shellcheck source=lib/restart.sh
. "$here/lib/restart.sh"
# shellcheck source=lib/summary.sh
. "$here/lib/summary.sh"

trap 'failure="Interrupted by Ctrl-C"; exit 130' INT
trap 'failure="Interrupted by SIGTERM"; exit 143' TERM
trap finish EXIT

case "$mode" in
    all) if [[ ${SKIP_LONG20:-0} == 1 ]]; then last_phase=long; else last_phase=long20; fi ;;
    cuts-long) last_phase=long20 ;;
    restart-short) last_phase=short ;;
    *) last_phase=$mode ;;
esac

case "$mode" in
    all) run_all || exit 1 ;;
    cuts-long) run_long_cuts || exit 1 ;;
    dry) run_dry || exit 1 ;;
    short)
        if [[ $wifi == echo ]]; then
            echo "Expected duration: about 2 minutes with SHORT_CUT_SECS=10."
        else
            echo "Expected duration: about 7 to 9 minutes."
        fi
        run_cut short "$short_cut" "$cut_tail" || exit 1
        ;;
    long) echo "Expected duration: about 11 to 13 minutes."; run_cut long 360 "$cut_tail" || exit 1 ;;
    long20) echo "Expected duration: about 37 to 39 minutes."; run_cut long20 1200 "$long20_tail" || exit 1 ;;
    restart) run_restart || exit 1 ;;
    restart-short)
        echo "Expected duration: about 21 minutes plus restart and Wi-Fi recovery time."
        run_restart && settle && run_cut short "$short_cut" "$cut_tail" || exit 1
        ;;
    listings) run_listings || exit 1 ;;
esac
