# shellcheck shell=bash disable=SC2154,SC2034
run_dry() {
    local duration=90 rehearsal=0
    if [[ $mode == dry ]]; then
        rehearsal=$fill_during_cut
        # Long enough after the fill for the next ledger update
        duration=$((duration + rehearsal * 150))
        echo "Expected duration: about $((2 + rehearsal * 3)) minutes."
    fi
    start_observer dry observe "$duration" || return 1
    echo "Paper preflight is running for about $duration s."
    if (( rehearsal )); then
        # A failure shows in the phase result and the rehearsal verdict.
        # A marketable order must not join a hold, so the resting order goes first
        countdown 20 "Fill rehearsal" &&
            grep -q ' ORDER resting Accepted ' "$phase_dir/observer.log" &&
            restart_fill || :
    fi
    if ! phase_result; then
        failure="Preflight failed. ${failure:-See dry/observer.log}"
        name_hold
        return 1
    fi
    if ! awk -F '\t' '
        / CANCEL shutdown O-/ { cancels++ }
        $1 == "VERDICT" && $2 == "Shutdown cancels" && $3 == "PASS" { passed = 1 }
        END { exit !(cancels == 2 && passed) }
    ' "$phase_dir/observer.log"; then
        failure="Preflight did not confirm both node shutdown cancels"
        return 1
    fi
    if grep -q 'COUNT book_l2=0$' "$phase_dir/observer.log"; then
        failure="Preflight got no market depth rows for EUR/USD. See the depth notice in dry/node.log"
        return 1
    fi
}

run_control() {
    if ! nc -z -G 1 127.0.0.1 "$port" >/dev/null 2>&1; then
        failure="TWS control failed. Port $port is closed. Check TWS login and dialogs"
        return 1
    fi
    start_observer control control 90 || return 1
    echo "Checking AAPL contract details and 60 s of live EUR/USD streams."
    if ! phase_result || ! grep -q 'CONTROL PASS' "$phase_dir/observer.log"; then
        failure="TWS control failed. Check TWS login and dialogs, then see control/observer.log and control/node.log"
        return 1
    fi
}

cuts_seconds() {
    local seconds=$((2 * (warmup + cut_tail + stop_secs + history_arm_secs + history_tail_secs) + short_cut + 360 + settle_secs))
    if [[ ${SKIP_LONG20:-0} != 1 ]]; then
        seconds=$((seconds + settle_secs + warmup + 1200 + long20_tail + stop_secs + history_arm_secs + history_tail_secs))
    fi
    echo "$seconds"
}

run_all() {
    local remaining expected end_time
    remaining=$(cuts_seconds)
    expected=$((remaining + 180 + 2 * stop_secs))
    if [[ ${SKIP_RESTART:-0} != 1 ]]; then
        expected=$((expected + warmup + 600 + stop_secs))
    fi
    printf 'Expected duration: about %s minutes. TWS restart and Wi-Fi recovery can add time.\n' "$(((expected + 30) / 60))"
    run_dry && run_restart && run_control || return 1
    end_time=$(date -u -r "$(($(date -u +%s) + remaining))" +%H:%M)
    printf 'The confirmed cuts run unattended until about %s UTC\n' "$end_time"
    run_cut short "$short_cut" "$cut_tail" && settle && run_cut long 360 "$cut_tail" || return 1
    if [[ ${SKIP_LONG20:-0} != 1 ]]; then
        settle && run_cut long20 1200 "$long20_tail" || return 1
    else
        echo "20-minute cut skipped (SKIP_LONG20=1)."
    fi
}

run_long_cuts() {
    echo "Expected duration: about 52 minutes plus Wi-Fi recovery and any extra evidence waits."
    run_dry && run_control || return 1
    run_cut long 360 "$cut_tail" && settle && run_cut long20 1200 "$long20_tail"
}
