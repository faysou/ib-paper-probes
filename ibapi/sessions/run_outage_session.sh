#!/usr/bin/env bash
# shellcheck source-path=SCRIPTDIR disable=SC2016 # backticks in printf formats are Markdown
# Unattended outage session (macOS): cuts the Wi-Fi four times on a fixed plan, with the probes
# that need each cut running around it, and ends with Wi-Fi on. The cuts take the whole machine
# offline, so nothing may depend on a person or a remote session while it runs.
#
#   sessions/run_outage_session.sh [--confirm CUT] [--dry-run | --plan] [--force]
#                                  [--ignore-reset-window] [--must-end-by HH:MM |
#                                  --restart-at HH:MM] [interface]
#
# interface        the Wi-Fi device (default en0).
# --confirm CUT    allow the cuts; without it, type CUT at the prompt.
# --dry-run        do everything except turn Wi-Fi off: the cuts are simulated with a file the
#                  probes' connectivity check reads; short timings; no confirmation.
# --plan           print the timeline and the longest duration, then exit.
# --force          go on when another program holds a TWS API connection, or when TWS reports a
#                  farm not OK before the first cut.
# --ignore-reset-window  allow a session that overlaps IB's daily reset, [21:45, 22:30) UTC.
# --restart-at HH:MM     your TWS auto-restart time in UTC; the session must end 5 minutes before
#                  it, so it refuses to start when it could still run then.
# --must-end-by HH:MM    the latest end in UTC, instead of --restart-at minus 5 minutes.
#
# Give --restart-at when TWS restarts by itself: without it or --must-end-by, no end is checked.
#
# Output: runs/session-<UTC stamp>/ (git-ignored): driver.log, watchdog.log, one <probe>.out per
# probe, logs/ (run logs), and SESSION.md written at the end.

set -u

SESSIONS=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=session_lib.sh
. "$SESSIONS/session_lib.sh"

INTERFACE=en0
DRY_RUN=0
PLAN_ONLY=0
FORCE=0
IGNORE_RESET=0
RESTART_AT=""
MUST_END_BY=""
CONFIRM=""

while [ $# -gt 0 ]; do
    case "$1" in
        --confirm) CONFIRM=$2; shift ;;
        --dry-run) DRY_RUN=1 ;;
        --plan) PLAN_ONLY=1 ;;
        --force) FORCE=1 ;;
        --ignore-reset-window) IGNORE_RESET=1 ;;
        --restart-at) RESTART_AT=$2; shift ;;
        --must-end-by) MUST_END_BY=$2; shift ;;
        -h | --help) sed -n '3,26p' "$0"; exit 0 ;;
        -*) echo "unknown option $1" >&2; exit 2 ;;
        *) INTERFACE=$1 ;;
    esac
    shift
done

if [ $DRY_RUN = 1 ]; then
    READY_MAX=60; A_OFF=40; A_AFTER=240; GAP_OK=20
    B_OFF=5; C_OFF=10; BC_GAP=30; BC_RECORD=20; BC_AFTER=60
    D_OFF=40; D_AFTER=150; POST=30; NOTICE_WAIT=15; FARM_AFTER=10
else
    READY_MAX=60; A_OFF=300; A_AFTER=330; GAP_OK=120
    B_OFF=5; C_OFF=10; BC_GAP=100; BC_RECORD=90; BC_AFTER=150
    D_OFF=720; D_AFTER=240; POST=180; NOTICE_WAIT=150; FARM_AFTER=120
fi
PRE=60
CLEANUP=60
WIFI_ON_MAX=60
PHASE_A=$((READY_MAX + A_OFF + A_AFTER))
PHASE_BC=$((READY_MAX + B_OFF + BC_GAP + C_OFF + BC_AFTER))
PHASE_D=$((READY_MAX + D_OFF + D_AFTER))
PLANNED=$((PRE + PHASE_A + GAP_OK + PHASE_BC + GAP_OK + PHASE_D + POST + CLEANUP))
LONGEST=$((PLANNED + 4 * WIFI_ON_MAX + 120))
WATCHDOG_MARGIN=600

print_plan() {
    t0=${1:-$(epoch_now)}
    at() { printf '%s  +%2d:%02d  ' "$(hm_of $((t0 + $1)))" $(($1 / 60)) $(($1 % 60)); }
    t=0
    echo "Outage session plan$([ $DRY_RUN = 1 ] && echo ' (dry run: no Wi-Fi change)'), interface $INTERFACE; times UTC, latest case of each step"
    at $t; echo "preflight: build, TWS and paper guard, no probe order open, no other API client, Wi-Fi On; watchdog started"
    t=$((t + PRE))
    at $t; echo "cut A: start link_session_during_outage, orders_pending_1104, positions --outage, orders_listing_held_reply, orders_held --outage, farm_hmds_inactive --cut"
    at $((t + READY_MAX)); echo "cut A: Wi-Fi off for ${A_OFF} s (once all are READY, at the latest here)"
    at $((t + READY_MAX + A_OFF)); echo "cut A: Wi-Fi on; probes finish (at most ${A_AFTER} s)"
    t=$((t + PHASE_A))
    at $t; echo "wait for TWS farms OK (at most ${GAP_OK} s)"
    t=$((t + GAP_OK))
    at $t; echo "cuts B and C: start link_short_cut --cuts ${B_OFF},${C_OFF} --record ${BC_RECORD}"
    at $((t + READY_MAX)); echo "cut B: Wi-Fi off for ${B_OFF} s"
    at $((t + READY_MAX + B_OFF + BC_GAP)); echo "cut C: Wi-Fi off for ${C_OFF} s (${BC_GAP} s after cut B ended)"
    at $((t + READY_MAX + B_OFF + BC_GAP + C_OFF)); echo "cut C: Wi-Fi on; link_short_cut finishes (at most ${BC_AFTER} s)"
    t=$((t + PHASE_BC))
    at $t; echo "wait for TWS farms OK (at most ${GAP_OK} s)"
    t=$((t + GAP_OK))
    at $t; echo "cut D: start link_long_outage"
    at $((t + READY_MAX)); echo "cut D: Wi-Fi off for ${D_OFF} s"
    at $((t + READY_MAX + D_OFF)); echo "cut D: Wi-Fi on; link_long_outage finishes (at most ${D_AFTER} s)"
    t=$((t + PHASE_D))
    at $t; echo "post: wait for the network and TWS restored (at most ${POST} s), order check and cleanup, SESSION.md"
    t=$((t + POST + CLEANUP))
    at $t; echo "end (planned latest); Wi-Fi off in total $((A_OFF + B_OFF + C_OFF + D_OFF)) s"
    typical=$((PLANNED - (A_AFTER - 200) - (BC_AFTER - 100) - (D_AFTER - 90) - (2 * GAP_OK - 30) - (3 * READY_MAX - 45) - (POST - 20)))
    echo "planned latest end: +$((PLANNED / 60)):$(printf '%02d' $((PLANNED % 60))) ($PLANNED s); typical about $((typical / 60)) min (probes end as in earlier runs, farms OK at once)"
    echo "longest, with every Wi-Fi-on retry: $((LONGEST / 60)) min ($LONGEST s); the watchdog turns Wi-Fi on at +$(((LONGEST + WATCHDOG_MARGIN) / 60)) min whatever happens"
}

if [ $PLAN_ONLY = 1 ]; then
    print_plan
    exit 0
fi
[ $DRY_RUN = 1 ] || confirm CUT "$CONFIRM"

STAMP=$(date -u +%Y%m%dT%H%M%SZ)
SESSION_DIR="$ROOT/runs/session-$STAMP$([ $DRY_RUN = 1 ] && echo -dry)"
mkdir -p "$SESSION_DIR/logs"
SIMULATED="$SESSION_DIR/dry-run-wifi-off"
START=$(epoch_now)
FINISHED=0
KILLED=""
CUTS="$SESSION_DIR/cuts.tsv"
: >"$CUTS"
log "outage session $STAMP, interface $INTERFACE, dry run $DRY_RUN, driver pid $$"
print_plan "$START" >"$SESSION_DIR/plan.txt"
cat "$SESSION_DIR/plan.txt" >>"$SESSION_DIR/driver.log"

refuse() {
    log "REFUSED: $*"
    if [ $DRY_RUN = 1 ]; then
        log "(dry run: going on)"
        return 0
    fi
    FINISHED=1
    touch "$SESSION_DIR/driver.done"
    exit 3
}

wifi_state() {
    if [ $DRY_RUN = 1 ]; then
        if [ -e "$SIMULATED" ]; then echo Off; else echo On; fi
    else
        networksetup -getairportpower "$INTERFACE" 2>/dev/null | awk '{print $NF}'
    fi
}

wifi_off() {
    if [ $DRY_RUN = 1 ]; then
        log "DRY RUN: would run: networksetup -setairportpower $INTERFACE off"
        touch "$SIMULATED"
        return 0
    fi
    log "networksetup -setairportpower $INTERFACE off"
    networksetup -setairportpower "$INTERFACE" off >>"$SESSION_DIR/driver.log" 2>&1
    sleep 1
    [ "$(wifi_state)" = Off ]
}

wifi_on() {
    if [ $DRY_RUN = 1 ]; then
        log "DRY RUN: would run: networksetup -setairportpower $INTERFACE on ($1)"
        rm -f "$SIMULATED"
        return 0
    fi
    tries=0
    while [ $tries -lt 12 ]; do
        log "networksetup -setairportpower $INTERFACE on ($1, try $((tries + 1)))"
        networksetup -setairportpower "$INTERFACE" on >>"$SESSION_DIR/driver.log" 2>&1
        sleep 3
        if [ "$(wifi_state)" = On ]; then
            return 0
        fi
        tries=$((tries + 1))
        sleep 2
    done
    log "WARNING: Wi-Fi still not on after 12 tries; the watchdog keeps trying until its deadline"
    return 1
}

net_up() {
    if [ $DRY_RUN = 1 ]; then
        [ ! -e "$SIMULATED" ]
    else
        curl -s -m 3 -o /dev/null https://1.1.1.1/ || curl -s -m 3 -o /dev/null https://8.8.8.8/
    fi
}

# One cut: name, seconds off. Appends "name off_utc on_utc planned status" to cuts.tsv.
run_cut() {
    cut_name=$1
    cut_secs=$2
    cut_off=$(epoch_now)
    if wifi_off; then
        log "cut $cut_name: Wi-Fi off at $(utc_of "$cut_off") for $cut_secs s"
        pause "$cut_secs"
        cut_on=$(epoch_now)
        wifi_on "end of cut $cut_name"
        log "cut $cut_name: Wi-Fi on at $(utc_of "$cut_on") ($((cut_on - cut_off)) s off)"
        printf '%s %s %s %s made\n' "$cut_name" "$(utc_of "$cut_off")" "$(utc_of "$cut_on")" "$cut_secs" >>"$CUTS"
    else
        log "cut $cut_name: Wi-Fi did not turn off (state $(wifi_state)); cut skipped"
        wifi_on "after a failed off"
        printf '%s %s - %s skipped\n' "$cut_name" "$(utc_of "$cut_off")" "$cut_secs" >>"$CUTS"
    fi
}

wait_farms() {
    log "waiting up to $1 s for TWS to report its link and farms OK"
    if session_check tws --wait-ok "$1"; then
        log "$(last_check_line)"
    else
        log "not OK after $1 s: $(last_check_line) (going on)"
    fi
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
    if [ "$FINISHED" = 1 ]; then
        return
    fi
    log "exit trap (status $status): Wi-Fi on first"
    if [ "$(wifi_state)" != On ]; then
        wifi_on "exit trap"
    else
        log "Wi-Fi is on"
    fi
    stop_probes
    cleanup_orders
    write_summary "ended early (status $status)"
    touch "$SESSION_DIR/driver.done"
    log "session ended early; see $SESSION_DIR/SESSION.md"
}

cleanup_orders() {
    session_check orders
    open_status=$?
    log "order check: $(last_check_line)"
    extra=""
    for entry in orders_held_outage:902 orders_pending_1104:922 orders_listing_held_reply:923; do
        probe=${entry%%:*}
        case " $KILLED " in
            *" $probe "*)
                ids=$(placed_ids "$probe" "${entry##*:}")
                [ -n "$ids" ] && extra="$extra,$ids"
                ;;
        esac
    done
    extra=${extra#,}
    if [ $open_status != 0 ] || [ -n "$extra" ]; then
        log "cancelling the probes' open orders${extra:+ and $extra}"
        if [ -n "$extra" ]; then session_check cancel --ids "$extra"; else session_check cancel; fi
    fi
    session_check orders
    log "order check: $(last_check_line)"
}

# shellcheck disable=SC2086 # file lists split into words
write_summary() {
    outcome=$1
    md="$SESSION_DIR/SESSION.md"
    probe_outs=""
    for out in "$SESSION_DIR"/*.out; do
        case "$out" in *checks.out | *'*.out') ;; *) probe_outs="$probe_outs $out" ;; esac
    done
    {
        printf '# Outage session %s\n\n' "$STAMP"
        printf -- '- Outcome: %s\n' "$outcome"
        printf -- '- Interface: %s; dry run: %s; started %s; ended %s\n' "$INTERFACE" "$DRY_RUN" "$(utc_of "$START")" "$(utc_now)"
        printf -- '- Library: `%s`\n' "$(grep '^ibapi' "$ROOT/Cargo.toml")"
        printf -- '- Watchdog log: `watchdog.log`\n\n'
        printf '## Cuts\n\n'
        printf '| Cut | Wi-Fi off (script) | Wi-Fi on (script) | Check saw down | Check saw up | First 1100 | Restore notice |\n'
        printf '| --- | --- | --- | --- | --- | --- | --- |\n'
        while read -r c_name c_off c_on c_secs c_status; do
            [ -n "$c_name" ] || continue
            files=$(cut_files "$c_name")
            from="${c_off%Z}.000Z"
            down=$(first_after "$from" 'NET down' $files)
            up=$(first_after "$from" 'NET up' $files)
            lost=$(first_after "$from" 'code=1100' $files)
            back=$(first_after "$from" 'code=110[12]' $files)
            code=$(printf '%s' "$back" | grep -o 'code=110[12]' | head -n 1)
            printf '| %s (%s s, %s) | %s | %s | %s | %s | %s | %s |\n' "$c_name" "$c_secs" "$c_status" "$c_off" "$c_on" \
                "${down%% *}" "${up%% *}" "${lost%% *}" "${back:+${back%% *} ${code#code=}}"
        done <"$CUTS"
        printf '\nCheck times come from the probes'"'"' connectivity checks; notice times from any probe client of that cut.\n\n'
        printf '## Probes\n\n'
        for out in $probe_outs; do
            probe_summary "$(basename "$out" .out)"
        done
        printf '## Library spec-gap warnings\n\n'
        gaps=$(grep -h 'spec gap' $probe_outs 2>/dev/null | sed 's/^.*spec gap/spec gap/' | sort | uniq -c)
        if [ -n "$gaps" ]; then printf '%s\n' "$gaps" | sed 's/^/    /'; else printf 'None logged.\n'; fi
        printf '\n## Orders left open\n\n'
        grep -h -e 'ORDER OPEN' -e 'ORDERS:' -e 'CANCEL client' -e 'ORDERS UNKNOWN' "$SESSION_DIR/checks.out" 2>/dev/null | tail -n 12 | sed 's/^.*\[check\] /- /'
        printf '\nThe last line is the final check. A probe stopped by the driver: %s\n' "${KILLED:-none}"
    } >"$md"
    log "wrote $md"
}

# The probe outputs of a cut.
cut_files() {
    case "$1" in
        A) for f in link_session_during_outage orders_pending_1104 positions_outage orders_listing_held_reply orders_held_outage farm_hmds_inactive_cut; do printf '%s ' "$SESSION_DIR/$f.out"; done
           ;;
        B | C) printf '%s' "$SESSION_DIR/link_short_cut.out" ;;
        D) printf '%s' "$SESSION_DIR/link_long_outage.out" ;;
    esac
}

# Earliest line at or after a UTC time matching a pattern: "<UTC> <file>: <line>".
first_after() {
    fa_from=$1
    fa_pattern=$2
    shift 2
    for f in "$@"; do
        [ -f "$f" ] || continue
        grep -h -e "$fa_pattern" "$f" 2>/dev/null | while IFS= read -r line; do
            s=$(printf '%s' "$line" | stamp_of)
            [ -n "$s" ] && [ ! "$s" \< "$fa_from" ] && printf '%s %s\n' "$s" "$(basename "$f")"
        done
    done | sort | head -n 1
}

# Preflight that changes nothing.
log "preflight"
if [ $IGNORE_RESET = 0 ]; then
    midnight=$((START - START % 86400))
    for day in 0 1; do
        w0=$((midnight + day * 86400 + 21 * 3600 + 45 * 60))
        w1=$((midnight + day * 86400 + 22 * 3600 + 30 * 60))
        if [ "$START" -lt "$w1" ] && [ $((START + LONGEST)) -gt "$w0" ]; then
            refuse "the session ($((LONGEST / 60)) min at most) would overlap IB's daily reset [21:45, 22:30) UTC; start at $(utc_of "$w1") or later, or pass --ignore-reset-window"
        fi
    done
fi
end_by=""
if [ -n "$MUST_END_BY" ]; then
    end_by=$(epoch_of_hm "$MUST_END_BY") || refuse "--must-end-by $MUST_END_BY is not HH:MM"
    end_from="--must-end-by $MUST_END_BY"
elif [ -n "$RESTART_AT" ]; then
    restart=$(epoch_of_hm "$RESTART_AT") || refuse "--restart-at $RESTART_AT is not HH:MM"
    end_by=$((restart - 300))
    end_from="the TWS restart at $RESTART_AT UTC minus 5 minutes"
fi
if [ -n "$end_by" ]; then
    if [ "$end_by" -gt "$START" ] && [ $((START + LONGEST)) -gt "$end_by" ]; then
        refuse "the session could still run at $(utc_of "$end_by") ($end_from): it lasts up to $((LONGEST / 60)) min; start by $(utc_of $((end_by - LONGEST)))"
    fi
    log "must end by $(utc_of "$end_by") ($end_from); latest end $(utc_of $((START + LONGEST)))"
fi
account_shape_ok || refuse "TWS_ACCOUNT does not hold a paper account code (DU and digits)"
wifi_device=$(networksetup -listallhardwareports 2>/dev/null | awk '/^Hardware Port: Wi-Fi/ {getline; print $2}')
[ "$wifi_device" = "$INTERFACE" ] || refuse "$INTERFACE is not the Wi-Fi device (Wi-Fi is ${wifi_device:-absent})"
power=$(networksetup -getairportpower "$INTERFACE" 2>/dev/null | awk '{print $NF}')
[ "$power" = On ] || refuse "networksetup -getairportpower $INTERFACE says ${power:-nothing}, not On"
route_if=$(route -n get default 2>/dev/null | awk '/interface:/ {print $2}')
if [ "$route_if" != "$INTERFACE" ]; then
    if [ $FORCE = 1 ]; then log "default route via ${route_if:-none}, not $INTERFACE (--force)"; else refuse "the default route goes via ${route_if:-none}, not $INTERFACE: a Wi-Fi cut would not cut the internet"; fi
fi
log "Wi-Fi $INTERFACE is On and carries the default route"
log "building the probes"
if ! (cd "$ROOT" && cargo build >>"$SESSION_DIR/build.log" 2>&1); then
    refuse "cargo build failed: see $SESSION_DIR/build.log"
fi

# The watchdog: detached, its own process group, before any cut.
DEADLINE=$((START + LONGEST + WATCHDOG_MARGIN))
set -m
nohup bash "$SESSIONS/outage_watchdog.sh" "$INTERFACE" "$$" "$DEADLINE" "$SESSION_DIR" "$DRY_RUN" >/dev/null 2>&1 &
WATCHDOG_PID=$!
set +m
disown "$WATCHDOG_PID" 2>/dev/null
log "watchdog pid $WATCHDOG_PID: turns Wi-Fi on at $(utc_of "$DEADLINE") whatever happens, or as soon as this driver is gone while Wi-Fi is off"
trap 'on_signal INT' INT
trap 'on_signal TERM' TERM
trap 'on_signal HUP' HUP
trap on_exit EXIT
caffeinate -i -w $$ >/dev/null 2>&1 &

if session_check tws; then
    log "$(last_check_line)"
else
    tws_status=$?
    if [ "$tws_status" = 3 ] && [ "$FORCE" = 1 ]; then
        log "TWS not OK: $(last_check_line) (--force)"
    else
        refuse "TWS not ready (exit $tws_status): $(last_check_line)"
    fi
fi
session_check orders || refuse "a probe order is open: $(last_check_line); run ibprobe cancel first"
log "$(last_check_line)"
clients=$(tws_clients)
if [ -n "$clients" ]; then
    if [ $FORCE = 1 ]; then log "API clients connected (--force): $(printf '%s' "$clients" | tr '\n' ';')"; else refuse "other programs hold TWS API connections: $(printf '%s' "$clients" | tr '\n' ';')"; fi
else
    log "no other TWS API client connected"
fi

export IB_PROBES_UNATTENDED=1
export IB_PROBES_RUN_DIR="$SESSION_DIR/logs"
export IB_PROBES_NOTICE_WAIT=$NOTICE_WAIT
export IB_PROBES_CUT_WAIT=$((READY_MAX + 180))
if [ $DRY_RUN = 1 ]; then export IB_PROBES_SIMULATED_DOWN="$SIMULATED"; fi

log "cut A"
export IB_PROBES_RESTORE_WAIT=$((A_OFF + 180))
start_probe link_session_during_outage "$IBPROBE" run link_session_during_outage
start_probe orders_pending_1104 "$IBPROBE" run orders_pending_1104
start_probe positions_outage "$IBPROBE" run positions_cancel_and_outage --outage
start_probe orders_listing_held_reply "$IBPROBE" run orders_listing_held_reply
start_probe orders_held_outage "$IBPROBE" run orders_held --outage
start_probe farm_hmds_inactive_cut "$IBPROBE" run farm_hmds_inactive --cut --after-restore "$FARM_AFTER"
wait_ready "$READY_MAX" link_session_during_outage orders_pending_1104 positions_outage orders_listing_held_reply orders_held_outage farm_hmds_inactive_cut
run_cut A "$A_OFF"
wait_probes "$A_AFTER"
wait_farms "$GAP_OK"

log "cuts B and C"
export IB_PROBES_RESTORE_WAIT=$((C_OFF + 180))
export IB_PROBES_CUT_WAIT=$((READY_MAX + BC_GAP + BC_RECORD + 120))
start_probe link_short_cut "$IBPROBE" run link_short_cut --cuts "$B_OFF,$C_OFF" --record "$BC_RECORD"
wait_ready "$READY_MAX" link_short_cut
run_cut B "$B_OFF"
pause "$BC_GAP"
run_cut C "$C_OFF"
wait_probes "$BC_AFTER"
wait_farms "$GAP_OK"

log "cut D"
export IB_PROBES_RESTORE_WAIT=$((D_OFF + 180))
export IB_PROBES_CUT_WAIT=$((READY_MAX + 180))
start_probe link_long_outage "$IBPROBE" run link_long_outage --minutes $((D_OFF / 60))
wait_ready "$READY_MAX" link_long_outage
run_cut D "$D_OFF"
wait_probes "$D_AFTER"

log "post: waiting up to $POST s for the network and TWS"
post_end=$(($(epoch_now) + POST))
until net_up && session_check tws; do
    if [ "$(epoch_now)" -ge "$post_end" ]; then
        log "network or TWS not back after $POST s: $(last_check_line)"
        break
    fi
    pause 5
done
if net_up; then
    log "network up per the driver's check"
else
    log "WARNING: the driver's check does not see the network"
fi
log "$(last_check_line)"
[ "$(wifi_state)" = On ] || wifi_on "post check"
cleanup_orders
write_summary "completed"
account_scan
FINISHED=1
touch "$SESSION_DIR/driver.done"
log "session done in $(($(epoch_now) - START)) s; Wi-Fi $(wifi_state); summary $SESSION_DIR/SESSION.md"
exit 0
