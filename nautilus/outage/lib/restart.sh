# shellcheck shell=bash disable=SC2154,SC2034
run_restart() {
    if [[ $mode == restart ]]; then echo "Expected duration: about 12 minutes plus restart time."; fi
    if [[ ${SKIP_RESTART:-0} == 1 ]]; then
        echo "Restart skipped (SKIP_RESTART=1)."
        return
    fi
    if (( ! restart_confirmed )); then
        failure="TWS restart has no operator confirmation"
        return 1
    fi
    local deadline down reminder sessions
    # The observer also has to last through a late reopen
    start_observer restart verify-restart \
        "$((1200 + fill_during_cut * 180 + reopen_wait_secs - reopen_expected_secs + session_wait_secs))" || return 1
    countdown "$warmup" "TWS restart prompt" || return 1
    if ! grep -q 'READY resting order accepted and streams active' "$phase_dir/observer.log" 2>/dev/null; then
        failure="Restart phase has no confirmed resting order and stream baseline"
        name_hold
        return 1
    fi
    if (( fill_during_cut )); then
        restart_fill || return 1
        countdown 60 "TWS restart prompt" || return 1
    fi
    mark RESTART_PROMPT
    printf '\n\a%s\n%s\n\n' 'RESTART TWS NOW (File > Restart), then do nothing' \
        'The suite continues when the API port opens again.'
    deadline=$((SECONDS + 300))
    while nc -z -G 1 127.0.0.1 "$port" >/dev/null 2>&1; do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then
            mark RESTART_SKIPPED
            echo "Restart skipped. Port $port stayed open for 5 minutes."
            phase_result stop
            return
        fi
        sleep 1
    done
    mark PORT_DOWN
    sessions=$(grep -c 'Successfully reconnected to TWS/Gateway' "$phase_dir/node.log" || :)
    echo "TWS closed port $port. Answer any dialog or login on the TWS screen at once."
    down=$SECONDS
    reminder=$((down + reopen_expected_secs))
    until nc -z -G 1 127.0.0.1 "$port" >/dev/null 2>&1; do
        observer_alive || return 1
        if (( SECONDS >= down + reopen_wait_secs )); then
            failure="TWS port $port stayed closed for $((reopen_wait_secs / 60)) minutes after the restart"
            return 1
        fi
        if (( SECONDS >= reminder )); then
            printf '\n\aPort %s is still closed after %s s. Answer the "IBKR Trader Workstation" dialog or log in.\n' \
                "$port" "$((SECONDS - down))"
            printf 'The suite waits until %s minutes after the port closed.\n' "$((reopen_wait_secs / 60))"
            reminder=$((SECONDS + 60))
        fi
        sleep 1
    done
    mark PORT_UP
    echo "TWS port reopened. Waiting for an API session to answer."
    # TWS takes a connection and resets it while a warning on its screen waits for an answer
    deadline=$((SECONDS + session_wait_secs))
    reminder=$((SECONDS + 60))
    until (( $(grep -c 'Successfully reconnected to TWS/Gateway' "$phase_dir/node.log" || :) > sessions )); do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then
            failure="TWS port $port is open, but no API session answered for $((session_wait_secs / 60)) minutes"
            return 1
        fi
        if (( SECONDS >= reminder )); then
            printf '\n\aNo API session has answered yet. Answer any warning or dialog on the TWS screen.\n'
            reminder=$((SECONDS + 60))
        fi
        sleep 1
    done
    echo "TWS answers. Recording for 10 minutes."
    countdown 600 "Restart recording ends" || return 1
    mark BARS_CHECK
    deadline=$((SECONDS + 60))
    until grep -q 'HISTORY BARS complete\|HISTORY BARS failed' "$phase_dir/observer.log"; do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then break; fi
        sleep 1
    done
    phase_result stop
}
