# shellcheck shell=bash disable=SC2154,SC2034
run_cut() {
    local phase=$1 cut_secs=$2 before=$warmup after=$3 probe_mode=verify-cut deadline ends
    if [[ $wifi == echo ]]; then
        after=15
        probe_mode=observe
    elif (( ! cut_confirmed )); then
        failure="Wi-Fi cut has no operator confirmation"
        return 1
    fi
    start_observer "$phase" "$probe_mode" "$((before + cut_secs + after + 210 + history_arm_secs + history_tail_secs))" || return 1
    countdown "$before" "Wi-Fi cut" || return 1
    if ! grep -q 'READY resting order accepted and streams active' "$phase_dir/observer.log" 2>/dev/null; then
        failure="$phase has no confirmed resting order and stream baseline"
        name_hold
        return 1
    fi
    if [[ $wifi == auto ]]; then
        if ! internet_up; then
            failure="$phase cannot confirm internet connectivity before the cut"
            return 1
        fi
        if (( fill_race )); then
            arm_fill_probe && arm_tick_probe && fill_ready_for_cut || return 1
        else
            arm_tick_probe || return 1
            if (( fill_during_cut )); then arm_fill_probe || return 1; fi
        fi
        wifi_needs_restore=1
    fi
    if ! wifi_power off; then
        failure="$phase could not turn Wi-Fi off"
        return 1
    fi
    if [[ $wifi == auto ]]; then mark CUT; fi
    countdown "$cut_secs" "Wi-Fi restore" || return 1
    if (( fill_race )); then
        python3 -c 'from datetime import datetime, timezone; print(datetime.now(timezone.utc).isoformat(timespec="microseconds").replace("+00:00", "Z"), "RESTORE_START")' >> "$phase_dir/phase.log" || return 1
    fi
    if ! wifi_power on; then
        echo "Waiting for Wi-Fi to come back."
    fi
    if [[ $wifi == auto ]]; then
        deadline=$((SECONDS + 120))
        until networksetup -getairportpower "$wifi_device" | grep -q ': On$' && internet_up; do
            observer_alive || return 1
            if (( SECONDS >= deadline )); then
                failure="$phase connectivity did not return within 120 s of restore"
                return 1
            fi
            sleep 1
        done
        wifi_needs_restore=0
        mark RESTORE
    fi
    if (( fill_race )); then
        ends=$((SECONDS + after))
        deadline=$((SECONDS + 155))
        until grep -q '"kind": "stopped"' "$phase_dir/fill-race.jsonl"; do
            observer_alive || return 1
            if (( SECONDS >= deadline )); then break; fi
            sleep 0.25
        done
        mark FILL_RACE_UNWIND
        after=$((ends > SECONDS ? ends - SECONDS : 0))
    fi
    countdown "$after" "Post-restore recording ends" || return 1
    if [[ $wifi == auto ]]; then
        deadline=$((SECONDS + 60))
        until grep -Eq 'SNAPSHOT recovery (complete|incomplete)' "$phase_dir/observer.log"; do
            observer_alive || return 1
            if (( SECONDS >= deadline )); then break; fi
            sleep 1
        done
    fi
    if [[ $wifi == auto ]]; then
        wait_cut_observations || return 1
    fi
    if (( fill_during_cut )); then wait_fill_settled || return 1; fi
    phase_result stop
}

settle() {
    echo "Settling for $settle_secs s before the next phase."
    sleep "$settle_secs"
}
