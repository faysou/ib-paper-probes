# shellcheck shell=bash disable=SC2154,SC2034
mark() {
    printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >> "$phase_dir/phase.log"
}

stop_observer() {
    local status=0
    if [[ -n $pid ]]; then
        if [[ ${1:-} == stop ]] && kill -0 "$pid" 2>/dev/null; then
            kill -TERM "$pid" 2>/dev/null || :
        fi
        wait "$pid" || status=$?
        pid=
        wait "$redactor_pid" || status=1
        redactor_pid=
        rm -f "$phase_dir/node.pipe"
        if [[ -s $phase_dir/observer.log ]]; then
            "$observer" --replay-node-log "$phase_dir" | redact >> "$phase_dir/observer.log" || status=1
            if (( fill_race )); then
                python3 -B "$here/fill_race.py" "$phase_dir" |
                    redact >> "$phase_dir/observer.log" || status=1
            fi
        fi
        printf '%s ended at %s UTC\n' "${phase_dir##*/}" "$(date -u +%H:%M:%S)"
    fi
    return "$status"
}

cleanup() {
    restore_wifi || :
    if [[ $mode == listings ]]; then
        if [[ -n $pid ]]; then
            kill -TERM "$pid" 2>/dev/null || :
            wait "$pid" || :
        fi
        return
    fi
    if (( fill_during_cut )) && [[ -n $pid && -n $phase_dir ]] &&
        grep -q ' FILL_ARM$' "$phase_dir/phase.log" &&
        ! grep -Eq ' FILL PROBE (settled$|skipped)' "$phase_dir/observer.log"; then
        mark FILL_ABORT
        wait_fill_settled || :
    fi
    stop_observer stop || :
}

start_observer() {
    local phase=$1 observer_mode=$2 duration=$3
    phase_dir="$run_dir/$phase"
    mkdir "$phase_dir" || return 1
    : > "$phase_dir/phase.log" || return 1
    phases+=("$phase")
    if (( fill_race )); then mark FILL_RACE || return 1; fi
    printf '\n%s started at %s UTC\n' "$phase" "$(date -u +%H:%M:%S)"

    mkfifo "$phase_dir/node.pipe" || return 1
    redact < "$phase_dir/node.pipe" > "$phase_dir/node.log" &
    redactor_pid=$!
    (
        unset IBAPI_RECORDING_DIR IBAPI_RAW_CAPTURE_DIR
        export FILL_RACE="$fill_race"
        if (( fill_during_cut )) &&
            [[ $observer_mode =~ ^verify-(cut|restart)$ || $mode/$observer_mode == dry/observe ]]; then
            export FILL_DURING_CUT=1 NT_OUTAGE_CLIENT_BASE=930
        else
            export FILL_DURING_CUT=0
        fi
        args=(--mode "$observer_mode" --duration "$duration" --out-dir "$phase_dir")
        if [[ $observer_mode == verify-cut ]]; then
            exec python3 -B "$here/execution_wire.py" "$observer" "${args[@]}"
        fi
        exec "$observer" "${args[@]}"
    ) > "$phase_dir/node.pipe" 2>&1 &
    pid=$!
}

observer_alive() {
    if ! kill -0 "$pid" 2>/dev/null; then
        failure="${phase_dir##*/} process exited early"
        return 1
    fi
}

countdown() {
    local seconds=$1 message=$2
    while (( seconds > 0 )); do
        observer_alive || return 1
        if (( seconds <= 5 || seconds % 15 == 0 )); then
            printf '%s in %s s\n' "$message" "$seconds"
        fi
        sleep 1
        seconds=$((seconds - 1))
    done
}

phase_result() {
    local bad=0
    stop_observer "${1:-}" || bad=1
    if ! grep -q 'LEFTOVER none:' "$phase_dir/observer.log" 2>/dev/null; then
        failure="${phase_dir##*/} did not confirm zero leftover orders"
        return 1
    fi
    if (( bad )); then
        failure="${phase_dir##*/} observer reported an incomplete phase"
        return 1
    fi
}

# TWS keeps an order in ApiPending while something on its screen waits for an answer
name_hold() {
    if ! grep -q ' ORDER resting Accepted ' "$phase_dir/observer.log" 2>/dev/null &&
        grep -q 'Order status update for order O-[^ ]*: ApiPending' "$phase_dir/node.log" 2>/dev/null; then
        failure="TWS holds API orders in ApiPending, so none of them works. Answer the dialog or warning on the TWS screen, then rerun"
    fi
}
