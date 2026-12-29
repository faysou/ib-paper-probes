# shellcheck shell=bash disable=SC2154,SC2034
left_to_do() {
    local phase log cash
    for phase in ${phases[@]+"${phases[@]}"}; do
        log="$run_dir/$phase/observer.log"
        if ! grep -q 'LEFTOVER none:' "$log" 2>/dev/null; then
            printf '\nLeft to do: the %s phase did not confirm that its orders are cancelled. When TWS answers on port %s, cancel each working EUR/USD order in its Orders tab.\n' \
                "$phase" "$port"
        fi
        if (( fill_during_cut )) && grep -q ' FILL_ARM$' "$run_dir/$phase/phase.log" &&
            ! grep -Eq ' FILL PROBE (skipped|EUR cash restored=true$)' "$log" 2>/dev/null; then
            cash=$(awk -F '=' '/ FILL PROBE baseline EUR cash=/ { print $NF; exit }' "$log" 2>/dev/null) || cash=
            printf '\nLeft to do: the %s phase did not confirm its EUR cash. It was %s before the fill: compare the cash and the EUR.USD position in TWS.\n' \
                "$phase" "${cash:-unrecorded}"
        fi
    done
}

# A phase can record every check and still end with an error, which the reader would otherwise take
# for a run that broke off
stopped_incomplete() {
    [[ $failure == *"observer reported an incomplete phase"* ]]
}

stop_row() {
    local phase=${phases[${#phases[@]} - 1]} reason id cause='' recorded="Later phases did not run."
    # The observer prints why it ended as the last line of its node log that has no timestamp
    reason=$(awk '!/^[0-9][0-9][0-9][0-9]-/ && NF { line = $0 } END { gsub(/[|]/, "/", line); print line }' \
        "$run_dir/$phase/node.log" 2>/dev/null) || reason=
    id=$(printf '%s\n' "$reason" | grep -o 'O-[0-9][0-9-]*' | head -n 1) || id=
    if [[ -n $id ]]; then
        cause=$(awk -F '\t' -v id="$id" '
            $1 == "VERDICT" && index($4, id) {
                rank = $3 == "HELD" ? 1 : $3 == "FAIL" ? 2 : $3 == "INCONCLUSIVE" ? 3 : 0
                if (rank && (!best || rank < best)) { best = rank; found = $3 " | " $2 }
            }
            END { print found }
        ' "$run_dir/$phase/observer.log") || cause=
    fi
    local status=${cause%% | *}
    status=${status:-INCONCLUSIVE}
    if [[ $phase == "$last_phase" ]]; then recorded="All planned phases were recorded."; fi
    printf '| %s | Why the run stopped | %s | %s%s The observer ended with: %s |\n' \
        "$phase" "$status" "${cause:+Caused by the check ${cause#* | }. }" "$recorded" \
        "${reason:-no message, see node.log}"
}

summary() {
    if [[ $mode == listings ]]; then
        printf 'Listing capture in %s/listings\n' "$run_dir"
        if [[ -r $phase_dir/verdicts.tsv ]]; then cat "$phase_dir/verdicts.tsv"; fi
        if [[ -r $phase_dir/listing-wire.jsonl ]]; then
            awk '
                /"kind": "final_open_order_count"/ { print; found = 1 }
                END { if (!found) print "Final open order count unconfirmed." }
            ' "$phase_dir/listing-wire.jsonl"
        fi
        if [[ -n $failure ]]; then printf 'Stopped: %s.\n' "$failure"; fi
        return
    fi
    local phase log leftover question missing
    local questions=(
        "Keep-up-to-date bars" "Cancel after 10182" "5-second bars after cut"
        "Orders across cut" "API socket restart" "Quotes after restore"
        "Acceptance timing" "Shutdown cancels" "Minute bars after outage"
        "Historical ticks across cut" "Account summary across cut" "Fill commission sequence"
        "Cash per currency" "Equity across restart"
    )
    if [[ $mode == dry ]]; then questions+=("Minute bar rehearsal"); fi
    if (( fill_during_cut )); then
        if [[ $mode == dry ]]; then
            questions+=("Restart fill rehearsal")
        else
            questions+=("Fill during cut" "Order recovered after link restore" "Fills across restart")
        fi
        questions+=("Cash and position after fills")
    fi
    if (( fill_race )); then
        questions+=("Terminal row before execution" "Restore evidence before 1102" "Node inferred fill")
    fi
    {
        printf '# Paper TWS outage run\n\nLogs: %s\n\n' "$run_dir"
        if [[ -n $failure ]]; then
            printf 'Stopped: %s.' "$failure"
            if stopped_incomplete && [[ ${phases[${#phases[@]} - 1]} == "$last_phase" ]]; then
                printf ' All planned phases were recorded.'
            fi
            printf '\n\n'
        fi
        printf 'Phases started: %s\n\n' "${phases[*]:-none}"
        printf '| Phase | Check | Verdict | Evidence |\n| --- | --- | --- | --- |\n'
        for phase in ${phases[@]+"${phases[@]}"}; do
            log="$run_dir/$phase/observer.log"
            for question in "${questions[@]}"; do
                # The restart and cut phases ask different questions about their fills
                case "$phase/$question" in
                    "restart/Fill during cut"|"restart/Order recovered after link restore") continue ;;
                    "dry/Fill during cut"|"dry/Order recovered after link restore") continue ;;
                    "control/Fill during cut"|"control/Order recovered after link restore") continue ;;
                    "control/Cash per currency"|"control/Cash and position after fills") continue ;;
                    restart/*) ;;
                    */"Fills across restart"|*/"Equity across restart") continue ;;
                esac
                printf '| %s | %s | ' "$phase" "$question"
                missing="NOT OBSERVED"
                if [[ $question == "Terminal row before execution" ||
                      $question == "Restore evidence before 1102" ||
                      $question == "Node inferred fill" ]]; then
                    missing="INCONCLUSIVE"
                fi
                if [[ -r $log ]]; then
                    awk -F '\t' -v question="$question" -v missing="$missing" '
                        $1 == "VERDICT" && $2 == question {
                            gsub(/[|]/, "/", $4); printf "%s | %s |\n", $3, $4; found=1
                        }
                        /LEFTOVER none:/ { finished = 1 }
                        END {
                            if (!found) print missing " | " (finished ? "No verdict from this phase" : "Observer did not finish") " |"
                        }
                    ' "$log"
                else
                    printf '%s | No observer log |\n' "$missing"
                fi
            done
            leftover=$(awk '/LEFTOVER none:/ { result="none" } /LEFTOVER .*failed|LEFTOVER .*still open/ { result="check log" } END { print result ? result : "unconfirmed" }' "$log" 2>/dev/null) || leftover=unconfirmed
            printf '| %s | Leftover orders | %s | observer.log |\n' "$phase" "$leftover"
        done
        if stopped_incomplete; then stop_row; fi
        left_to_do
    } | redact | tee "$run_dir/summary.md"
}

finish() {
    local status=$?
    trap - EXIT INT TERM
    cleanup
    summary
    exit "$status"
}
trap finish EXIT
