# shellcheck shell=bash disable=SC2154,SC2034
arm_tick_probe() {
    local attempt attempts=$history_attempts arm_deadline=0
    local label first_line dispatched deadline page_sent response reason
    if (( fill_race )); then
        attempts=1
        arm_deadline=$((SECONDS + 5))
    fi
    for ((attempt=1; attempt <= attempts; attempt++)); do
        label="before-$attempt"
        first_line=$(wc -l < "$phase_dir/node.log")
        mark "HISTORY_START $label"
        deadline=$((SECONDS + history_farm_wait_secs))
        if (( arm_deadline )); then deadline=$arm_deadline; fi
        until grep -q "OUTAGE TICKS request $label " "$phase_dir/observer.log"; do
            observer_alive || return 1
            if (( SECONDS >= deadline )); then
                break
            fi
            sleep 0.1
        done
        if ! grep -q "OUTAGE TICKS request $label " "$phase_dir/observer.log"; then
            reason="no eligible request after 15 s of stable cashhmds, or the previous request was still pending"
            mark "HISTORY_END $label"
            printf '%s tick attempt %s: %s\n' "$phase" "$attempt" "$reason"
            continue
        fi

        dispatched=$(awk -v label="$label" '$2 == "OUTAGE" && $3 == "TICKS" && $4 == "dispatch" && $5 == label { print $1; exit }' "$phase_dir/observer.log")
        deadline=$((SECONDS + history_page_wait_secs))
        if (( arm_deadline )); then deadline=$arm_deadline; fi
        while :; do
            observer_alive || return 1
            response=$(grep -m1 "OUTAGE TICKS response $label " "$phase_dir/observer.log") || response=
            if [[ -n $response ]]; then
                reason="request ended before the cut (${response#* status=})"
                break
            fi
            if page_sent=$(awk -v first_line="$first_line" -v dispatched="$dispatched" '
                function sortable(stamp) {
                    sub(/Z$/, "", stamp)
                    if (length(stamp) == 19) stamp = stamp "."
                    return substr(stamp "000000000", 1, 29)
                }
                NR > first_line && / WIRE OUT historical-ticks .* end=/ &&
                    (dispatched == "" || sortable($1) >= sortable(dispatched)) {
                    if (first == "") first = $NF
                    else if ($NF < first) { print $1; found = 1; exit }
                }
                END { if (!found) exit 1 }
            ' "$phase_dir/node.log") &&
                ! grep -q "OUTAGE TICKS response $label " "$phase_dir/observer.log"; then
                printf '%s HISTORY_PAGE_SENT\n' "$page_sent" >> "$phase_dir/phase.log"
                mark "HISTORY_SELECTED $label"
                return 0
            fi
            if (( SECONDS >= deadline )); then
                reason="no completed page and next page in flight before the arming deadline"
                break
            fi
            sleep 0.05
        done
        mark "HISTORY_END $label"
        printf '%s tick attempt %s: %s\n' "$phase" "$attempt" "$reason"
    done
    mark "HISTORY_NOT_OBSERVED After $attempts attempt(s): $reason"
    printf '%s historical ticks NOT OBSERVED after %s attempts. Proceeding with the cut.\n' \
        "$phase" "$attempts"
}

wait_cut_observations() {
    local deadline=$((SECONDS + history_tail_secs)) ticks=0 account=0 bars=0
    mark BARS_CHECK
    while :; do
        if grep -Eq ' HISTORY_NOT_OBSERVED ' "$phase_dir/phase.log" ||
            grep -q 'OUTAGE TICKS response reference ' "$phase_dir/observer.log"; then
            ticks=1
        fi
        if grep -q 'OUTAGE ACCOUNT post-restore' "$phase_dir/observer.log"; then
            account=1
        fi
        if grep -q 'HISTORY BARS complete\|HISTORY BARS failed' "$phase_dir/observer.log"; then
            bars=1
        fi
        if (( ticks && account && bars )); then return 0; fi
        observer_alive || return 1
        if (( SECONDS >= deadline )); then break; fi
        sleep 1
    done
    if (( ! ticks )); then
        mark "HISTORY_NOT_OBSERVED No reference tick response within the post-restore wait"
    fi
    if (( ! account )); then
        mark "ACCOUNT_NOT_OBSERVED No account summary update with a wire receipt after restore"
    fi
}

arm_fill_probe() {
    local deadline=$((SECONDS + 15))
    if (( fill_race )); then
        mark FILL_RACE_ARM
        until grep -q '"kind": "baseline_ready"' "$phase_dir/fill-race.jsonl" 2>/dev/null; do
            observer_alive || return 1
            if (( SECONDS >= deadline )); then
                failure="Fill-race sampler did not complete both baseline requests"
                return 1
            fi
            sleep 0.25
        done
        deadline=$((SECONDS + 25))
    fi
    mark FILL_ARM
    until grep -q ' FILL PROBE armed ' "$phase_dir/observer.log"; do
        observer_alive || return 1
        fill_ready_for_cut || return 1
        if (( SECONDS >= deadline )); then
            failure="Fill probe did not confirm working entry orders before the cut"
            return 1
        fi
        sleep 1
    done
    if (( fill_race )); then
        echo "Three paper EUR/USD entry orders are working. Fill-race sampling is active."
    fi
    fill_ready_for_cut
}

fill_ready_for_cut() {
    if grep -q ' FILL PROBE entry changed before cut' "$phase_dir/observer.log"; then
        failure="Fill probe order filled or closed before the cut"
        return 1
    fi
}

wait_fill_settled() {
    local deadline=$((SECONDS + 60))
    until grep -q ' FILL PROBE settled$' "$phase_dir/observer.log"; do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then
            failure="Fill probe could not confirm entry cancellation and quantity restoration"
            return 1
        fi
        sleep 1
    done
}

# A node start can wait for TWS replies that never end
wait_resting_accepted() {
    local deadline=$((SECONDS + 60))
    until grep -q ' ORDER resting Accepted ' "$phase_dir/observer.log"; do
        observer_alive || return 1
        if (( SECONDS >= deadline )); then
            echo "The first paper order was not accepted in time. Skipping the fill rehearsal."
            return 1
        fi
        sleep 1
    done
}

# The phase goes ahead whether or not the fill and its offset succeed
restart_fill() {
    mark FILL_ARM
    if grep -q ' FILL PROBE skipped' "$phase_dir/observer.log"; then
        echo "Fill skipped, see observer.log. Continuing."
        return 0
    fi
    if wait_fill_settled; then
        if ! grep -q ' FILL PROBE execution=' "$phase_dir/observer.log"; then
            echo "Entry did not fill. Continuing."
        fi
        return 0
    fi
    observer_alive || return 1
    echo "Fill or its offset did not finish. Check the paper EUR position. Continuing."
    mark FILL_ABORT
    wait_fill_settled || observer_alive || return 1
    failure=
}
