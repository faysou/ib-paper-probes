# shellcheck shell=bash disable=SC2154,SC2034
run_listings() {
    local deadline status=0 cut_secs=300
    if ! internet_up; then
        failure="Cannot confirm internet connectivity before the cut"
        return 1
    fi
    phase_dir="$run_dir/listings"
    mkdir "$phase_dir"
    python3 -B "$here/execution_wire.py" --listings "$phase_dir" &
    pid=$!
    deadline=$((SECONDS + 15))
    until grep -q '"kind": "armed"' "$phase_dir/listing-wire.jsonl" 2>/dev/null; do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then
            failure="Paper listing sessions did not arm"
            return 1
        fi
        sleep 0.05
    done
    printf 'Four paper listing sessions armed. Cutting Wi-Fi for %s s.\n' "$cut_secs"
    wifi_needs_restore=1
    if ! wifi_power off; then
        failure="Could not turn Wi-Fi off"
        return 1
    fi
    touch "$phase_dir/CUT"
    countdown "$cut_secs" "Wi-Fi restore" || return 1
    touch "$phase_dir/RESTORE_START"
    wifi_power on || echo "Waiting for Wi-Fi to come back."
    deadline=$((SECONDS + 120))
    until networksetup -getairportpower "$wifi_device" | grep -q ': On$' && internet_up; do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then
            failure="Connectivity did not return within 120 s of restore"
            return 1
        fi
        sleep 1
    done
    wifi_needs_restore=0
    touch "$phase_dir/RESTORED"
    printf 'Recording after Wi-Fi restore, then checking the open order count.\n'
    wait "$pid" || status=$?
    pid=
    if (( status )); then failure="Listing capture or final open order count incomplete"; fi
    return "$status"
}
