#!/usr/bin/env bash
# shellcheck source-path=SCRIPTDIR disable=SC2016 # backticks in printf formats are Markdown
# Unattended TWS restart session: started any time before a TWS auto-restart, it waits until 3
# minutes before it, runs the restart probes through it, cancels every probe order, and writes
# RESTART.md. It changes no network state.
#
#   sessions/run_restart_session.sh --restart-at HH:MM [--confirm RESTART] [--force]
#   sessions/run_restart_session.sh [--restart-at HH:MM] (--dry-run | --plan)
#
# --restart-at HH:MM  the TWS auto-restart time in UTC. Refuses to start when that time is past
#                or less than 2 minutes away.
# --confirm RESTART   confirm that TWS restarts at that time; without it, type RESTART.
# --dry-run      no waiting for the restart: starts at once with short timings, so each probe
#                runs its no-restart path to NOT OBSERVED and cancels its orders.
# --plan         print the timeline and exit.
# --force        go on when another program holds a TWS API connection.
#
# Output: runs/restart-<UTC stamp>/ (git-ignored): driver.log, one <probe>.out per probe, logs/,
# and RESTART.md written at the end.

set -u

# shellcheck source=session_lib.sh
. "$(cd "$(dirname "$0")" && pwd)/session_lib.sh"

DRY_RUN=0
PLAN_ONLY=0
FORCE=0
RESTART_AT=""
CONFIRM=""

while [ $# -gt 0 ]; do
    case "$1" in
        --confirm) CONFIRM=$2; shift ;;
        --dry-run) DRY_RUN=1 ;;
        --plan) PLAN_ONLY=1 ;;
        --force) FORCE=1 ;;
        --restart-at) RESTART_AT=$2; shift ;;
        -h | --help) sed -n '3,19p' "$0"; exit 0 ;;
        *) echo "unknown argument $1" >&2; exit 2 ;;
    esac
    shift
done

if [ $DRY_RUN = 1 ]; then
    LEAD=0; DROP_WAIT=20; HELD_WAIT=20; FINISH=200; TWS_WAIT=30
else
    LEAD=180; DROP_WAIT=480; HELD_WAIT=440; FINISH=480; TWS_WAIT=300
fi
CLEANUP=60

NOW=$(epoch_now)
if [ -z "$RESTART_AT" ]; then
    [ $DRY_RUN = 1 ] || [ $PLAN_ONLY = 1 ] || { echo "--restart-at HH:MM is required" >&2; exit 2; }
    RESTART_AT=$(hm_of $((NOW + 600)))
fi
RESTART=$(epoch_of_hm "$RESTART_AT") || { echo "--restart-at $RESTART_AT is not HH:MM" >&2; exit 2; }
if [ $DRY_RUN = 1 ]; then
    LAUNCH=$NOW
else
    LAUNCH=$((RESTART - LEAD))
fi

print_plan() {
    at() { printf '%s  ' "$(utc_of "$1")"; }
    echo "Restart session plan$([ $DRY_RUN = 1 ] && echo ' (dry run: no waiting, short timings)'); restart at $(utc_of "$RESTART"); times UTC"
    at "$NOW"; echo "start: check arguments, TWS_ACCOUNT and the confirmation; then wait"
    at "$LAUNCH"; echo "preflight (TWS answers, paper guard, no probe order open, no other API client, no outage session running); start connect_restart_refusal --wait $DROP_WAIT, orders_held --restart --restart-wait $HELD_WAIT"
    if [ $DRY_RUN = 0 ]; then
        at "$RESTART"; echo "TWS auto-restart (expected): sockets drop; probes record refusals, reconnects, link state, order survival"
    else
        at "$LAUNCH"; echo "the probes end NOT OBSERVED after waiting $DROP_WAIT s for a restart"
    fi
    at $((LAUNCH + LEAD + FINISH)); echo "probes stopped if still running; then TWS check (at most $TWS_WAIT s), cancel every probe order, RESTART.md"
    end=$((LAUNCH + LEAD + FINISH + TWS_WAIT + CLEANUP))
    at "$end"; echo "end (latest); running time from launch $(((end - LAUNCH) / 60)) min"
}

if [ $PLAN_ONLY = 1 ]; then
    print_plan
    exit 0
fi

if [ $DRY_RUN = 0 ] && [ $((RESTART - NOW)) -lt 120 ]; then
    echo "REFUSED: the restart at $(utc_of "$RESTART") is past or less than 2 minutes away" >&2
    exit 3
fi
account_shape_ok || { echo "REFUSED: TWS_ACCOUNT does not hold a paper account code (DU and digits)" >&2; exit 3; }
[ $DRY_RUN = 1 ] || confirm RESTART "$CONFIRM"

STAMP=$(date -u +%Y%m%dT%H%M%SZ)
SESSION_DIR="$ROOT/runs/restart-$STAMP$([ $DRY_RUN = 1 ] && echo -dry)"
mkdir -p "$SESSION_DIR/logs"
START=$NOW
FINISHED=0
KILLED=""
log "restart session $STAMP, restart at $(utc_of "$RESTART"), dry run $DRY_RUN, driver pid $$"
print_plan >"$SESSION_DIR/plan.txt"
cat "$SESSION_DIR/plan.txt" >>"$SESSION_DIR/driver.log"
caffeinate -i -w $$ >/dev/null 2>&1 &

cleanup_orders() {
    session_check orders
    open_status=$?
    log "order check: $(last_check_line)"
    extra=""
    case " $KILLED " in
        *" orders_held_restart "*) extra=$(placed_ids orders_held_restart 902) ;;
    esac
    if [ $open_status != 0 ] || [ -n "$extra" ]; then
        log "cancelling the probes' open orders${extra:+ and $extra}"
        if [ -n "$extra" ]; then session_check cancel --ids "$extra"; else session_check cancel; fi
    fi
    session_check orders
    log "order check: $(last_check_line)"
}

# shellcheck disable=SC2086 # file lists split into words
write_summary() {
    md="$SESSION_DIR/RESTART.md"
    probe_outs=""
    for out in "$SESSION_DIR"/*.out; do
        case "$out" in *checks.out | *'*.out') ;; *) probe_outs="$probe_outs $out" ;; esac
    done
    {
        printf '# TWS restart session %s\n\n' "$STAMP"
        printf -- '- Outcome: %s\n' "$1"
        printf -- '- Restart expected at %s; dry run: %s; started %s; probes launched %s; ended %s\n' "$(utc_of "$RESTART")" "$DRY_RUN" "$(utc_of "$START")" "$(utc_of "$LAUNCH")" "$(utc_now)"
        printf -- '- Library: `%s`\n\n' "$(grep '^ibapi' "$ROOT/Cargo.toml")"
        printf '## Restart timeline\n\n'
        grep -h -e '\[attempt\]' -e '\[retry\]' \
            "$SESSION_DIR/connect_restart_refusal.out" "$SESSION_DIR/orders_held_restart.out" 2>/dev/null | head -n 40 | sed 's/^/    /'
        printf '\n### Link state across the restart\n\n'
        grep -h '\[link/' $probe_outs 2>/dev/null | by_time | head -n 80 | sed 's/^/    /'
        printf '\n### Link notices (1100, 1101, 1102) on any client\n\n'
        grep -h -e 'code=110[012]' $probe_outs 2>/dev/null | by_time | head -n 20 | sed 's/^/    /'
        printf '\n## Probes\n\n'
        for out in $probe_outs; do
            probe_summary "$(basename "$out" .out)"
        done
        printf '## Library spec-gap warnings\n\n'
        gaps=$(grep -h 'spec gap' $probe_outs 2>/dev/null | sed 's/^.*spec gap/spec gap/' | sort | uniq -c)
        if [ -n "$gaps" ]; then printf '%s\n' "$gaps" | sed 's/^/    /'; else printf 'None logged.\n'; fi
        printf '\n## Orders left open\n\n'
        grep -h -e 'ORDER OPEN' -e 'ORDERS:' -e 'CANCEL client' -e 'ORDERS UNKNOWN' "$SESSION_DIR/checks.out" 2>/dev/null | tail -n 12 | sed 's/^.*\[check\] /- /'
        printf '\nThe last line is the final check. On a weekend a cancel can leave an order PendingCancel until the market opens; such a row is expected and TWS cancels it then. A probe stopped by the driver: %s\n' "${KILLED:-none}"
    } >"$md"
    log "wrote $md"
}

# shellcheck disable=SC2329 # run by trap
on_signal() {
    log "signal $1: ending the session early"
    exit 130
}

# shellcheck disable=SC2329 # run by trap
on_exit() {
    status=$?
    trap - INT TERM HUP
    [ "$FINISHED" = 1 ] && return
    log "exit trap (status $status): stopping probes and cancelling orders"
    stop_probes
    if [ -n "$PROBE_NAMES" ]; then
        cleanup_orders
        write_summary "ended early (status $status)"
    fi
    log "session ended early"
}
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap 'on_signal HUP' HUP
trap on_exit EXIT

if [ "$LAUNCH" -gt "$(epoch_now)" ]; then
    log "waiting until $(utc_of "$LAUNCH") (restart minus $((LEAD / 60)) minutes)"
    while [ "$(epoch_now)" -lt "$LAUNCH" ]; do
        left=$((LAUNCH - $(epoch_now)))
        [ $left -gt 30 ] && left=30
        pause "$left"
    done
fi

log "preflight"
# A shell running the outage script, not any command line that names it.
# shellcheck disable=SC2009 # pgrep cannot print the full command line on macOS
if ps -axo command= | grep -q '^[^ ]*sh [^ ]*run_outage_session\.sh'; then
    log "REFUSED: an outage session is still running"
    FINISHED=1
    exit 3
fi
if (cd "$ROOT" && cargo build >>"$SESSION_DIR/build.log" 2>&1); then
    log "build ok"
else
    log "REFUSED: cargo build failed: see $SESSION_DIR/build.log"
    FINISHED=1
    exit 3
fi
if session_check tws; then
    log "$(last_check_line)"
else
    tws_status=$?
    if [ $tws_status = 3 ]; then
        log "TWS answers but reports its link or a farm not OK: $(last_check_line) (going on)"
    else
        log "REFUSED: TWS does not answer or fails the paper guard (exit $tws_status): $(last_check_line)"
        FINISHED=1
        exit 3
    fi
fi
if ! session_check orders; then
    log "a probe order is open before the start: $(last_check_line); cancelling"
    session_check cancel
fi
clients=$(tws_clients)
if [ -n "$clients" ]; then
    if [ $FORCE = 1 ] || [ $DRY_RUN = 1 ]; then
        log "API clients connected (going on: --force or dry run): $(printf '%s' "$clients" | tr '\n' ';')"
    else
        log "REFUSED: other programs hold TWS API connections: $(printf '%s' "$clients" | tr '\n' ';')"
        FINISHED=1
        exit 3
    fi
else
    log "no other TWS API client connected"
fi

export IB_PROBES_UNATTENDED=1
export IB_PROBES_RUN_DIR="$SESSION_DIR/logs"
start_probe connect_restart_refusal "$IBPROBE" run connect_restart_refusal --wait "$DROP_WAIT"
start_probe orders_held_restart "$IBPROBE" run orders_held --restart --restart-wait "$HELD_WAIT"
wait_ready 90 connect_restart_refusal orders_held_restart
if [ $DRY_RUN = 0 ]; then
    log "waiting for the restart at $(utc_of "$RESTART")"
fi
wait_probes $((LEAD + FINISH))

log "post: TWS check (at most $TWS_WAIT s)"
post_end=$(($(epoch_now) + TWS_WAIT))
until session_check tws --wait-ok 30; do
    if [ "$(epoch_now)" -ge "$post_end" ]; then
        log "TWS not OK after $TWS_WAIT s: $(last_check_line)"
        break
    fi
    pause 10
done
log "$(last_check_line)"
cleanup_orders
write_summary "completed"
account_scan
FINISHED=1
log "restart session done; summary $SESSION_DIR/RESTART.md"
exit 0
