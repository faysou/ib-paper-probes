# shellcheck shell=bash disable=SC2016 # backticks in printf formats are Markdown
# Functions shared by run_outage_session.sh and run_restart_session.sh. Source it; it runs
# nothing by itself. Written for bash 3.2 (macOS /bin/bash) and POSIX tools.

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
IBPROBE="$ROOT/target/debug/ibprobe"
TWS_PORT=${TWS_PORT:-7497}

# Set by the caller before use: SESSION_DIR, DRY_RUN (0 or 1).
PROBE_PIDS=""
PROBE_NAMES=""

utc_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
epoch_now() { date -u +%s; }

# UTC text of an epoch, on BSD and GNU date.
utc_of() {
    date -u -r "$1" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -d "@$1" +%Y-%m-%dT%H:%M:%SZ
}

hm_of() {
    date -u -r "$1" +%H:%M 2>/dev/null || date -u -d "@$1" +%H:%M
}

log() {
    line="$(utc_now) [driver] $*"
    printf '%s\n' "$line"
    if [ -n "${SESSION_DIR:-}" ] && [ -d "$SESSION_DIR" ]; then
        printf '%s\n' "$line" >>"$SESSION_DIR/driver.log"
    fi
}

# Epoch of HH:MM UTC nearest to now within (-12 h, +12 h]: a past time within 12 hours stays
# past, so a caller can tell "already happened" from "tomorrow".
epoch_of_hm() {
    hm=$1
    case "$hm" in
        [0-2][0-9]:[0-5][0-9]) ;;
        *) return 1 ;;
    esac
    h=${hm%%:*}
    m=${hm##*:}
    now=$(epoch_now)
    midnight=$((now - now % 86400))
    at=$((midnight + 10#$h * 3600 + 10#$m * 60))
    if [ $((at - now)) -le -43200 ]; then
        at=$((at + 86400))
    elif [ $((at - now)) -gt 43200 ]; then
        at=$((at - 86400))
    fi
    printf '%s\n' "$at"
}

# Sleeps in a way a trap can interrupt.
pause() {
    sleep "$1" &
    wait $! 2>/dev/null
}

account_shape_ok() {
    case "${TWS_ACCOUNT:-}" in
        DU*[0-9]) case "${TWS_ACCOUNT#DU}" in *[!0-9]*) return 1 ;; *) return 0 ;; esac ;;
        *) return 1 ;;
    esac
}

# Runs `ibprobe orders|cancel|tws`, appending to checks.out.
session_check() {
    IB_PROBES_RUN_DIR="$SESSION_DIR/logs" "$IBPROBE" "$@" >>"$SESSION_DIR/checks.out" 2>&1 </dev/null
}

# Last `[check]` line session_check wrote.
last_check_line() {
    grep '\[check\]' "$SESSION_DIR/checks.out" 2>/dev/null | tail -n 1 | sed 's/^.*\[check\] //'
}

# Starts a probe in the background: name, then the command. Output goes to <name>.out.
start_probe() {
    name=$1
    shift
    "$@" >"$SESSION_DIR/$name.out" 2>&1 </dev/null &
    pid=$!
    PROBE_PIDS="$PROBE_PIDS $pid"
    PROBE_NAMES="$PROBE_NAMES $name:$pid"
    printf '%s %s %s\n' "$name" "$pid" "$*" >>"$SESSION_DIR/probes.tsv"
    log "started $name (pid $pid): $*"
}

alive_probes() {
    alive=""
    for pid in $PROBE_PIDS; do
        if kill -0 "$pid" 2>/dev/null; then
            alive="$alive $pid"
        fi
    done
    printf '%s\n' "$alive"
}

name_of_pid() {
    for entry in $PROBE_NAMES; do
        if [ "${entry##*:}" = "$1" ]; then
            printf '%s\n' "${entry%%:*}"
            return
        fi
    done
}

# Waits until every listed probe printed `READY:` (or a connected marker), or the limit.
wait_ready() {
    limit=$1
    shift
    deadline=$(($(epoch_now) + limit))
    while :; do
        missing=""
        for name in "$@"; do
            if ! grep -q 'READY:' "$SESSION_DIR/$name.out" 2>/dev/null; then
                missing="$missing $name"
            fi
        done
        if [ -z "$missing" ]; then
            log "ready: $*"
            return 0
        fi
        if [ "$(epoch_now)" -ge "$deadline" ]; then
            log "not ready after ${limit} s:$missing (going on)"
            return 1
        fi
        pause 1
    done
}

# Waits for the started probes to end, up to the limit; then stops the rest.
wait_probes() {
    limit=$1
    deadline=$(($(epoch_now) + limit))
    while [ -n "$(alive_probes | tr -d ' ')" ]; do
        if [ "$(epoch_now)" -ge "$deadline" ]; then
            log "probes still running after ${limit} s:$(alive_probes); stopping them"
            stop_probes
            return 1
        fi
        pause 2
    done
    log "all probes ended"
    reap_probes
    return 0
}

# Stops the started probes that still run: SIGTERM, then SIGKILL after 15 s. Only PIDs this
# script started.
stop_probes() {
    pids=$(alive_probes)
    [ -z "$(printf '%s' "$pids" | tr -d ' ')" ] && return 0
    for pid in $pids; do
        probe=$(name_of_pid "$pid")
        KILLED="$KILLED $probe"
        log "SIGTERM to $probe (pid $pid)"
        kill -TERM "$pid" 2>/dev/null
    done
    n=0
    while [ -n "$(alive_probes | tr -d ' ')" ] && [ $n -lt 15 ]; do
        pause 1
        n=$((n + 1))
    done
    for pid in $(alive_probes); do
        log "SIGKILL to $(name_of_pid "$pid") (pid $pid)"
        kill -KILL "$pid" 2>/dev/null
    done
    reap_probes
}

reap_probes() {
    for pid in $PROBE_PIDS; do
        wait "$pid" 2>/dev/null
    done
    PROBE_PIDS=""
}

# `<client>:<order>` pairs a stopped probe placed, read from its `place order <id>` lines, so a
# held order (in no listing) is cancelled too. Arguments: probe name, placing client id.
placed_ids() {
    grep -o 'place order [0-9][0-9]*' "$SESSION_DIR/$1.out" 2>/dev/null | awk -v c="$2" '{print c ":" $3}' | sort -u | tr '\n' ',' | sed 's/,$//'
}

# PIDs of processes other than TWS with a connection to the TWS API port; their command names.
tws_clients() {
    lsof -nP -iTCP:"$TWS_PORT" 2>/dev/null | awk -v port=":$TWS_PORT" '
        NR > 1 && $NF == "(LISTEN)" { listener[$2] = 1; next }
        NR > 1 { rows[NR] = $0; pid[NR] = $2; cmd[NR] = $1; name[NR] = $(NF - 1) }
        END {
            for (i in rows) {
                if (!(pid[i] in listener) && index(name[i], "->") && substr(name[i], length(name[i]) - length(port) + 1) == port) {
                    print pid[i] " " cmd[i]
                }
            }
        }' | sort -u
}

# First UTC timestamp on a log line.
stamp_of() {
    grep -o '20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9:.]*Z' | head -n 1
}

# Lines read from stdin, ordered by their UTC timestamp, exact repeats dropped.
by_time() {
    while IFS= read -r line; do
        printf '%s\t%s\n' "$(printf '%s' "$line" | stamp_of)" "$line"
    done | sort -u | cut -f 2-
}

# Earliest line in the given files matching a pattern, as "<UTC> <file>: <line>".
first_match() {
    pattern=$1
    shift
    for f in "$@"; do
        [ -f "$f" ] || continue
        grep -h -e "$pattern" "$f" 2>/dev/null | while IFS= read -r line; do
            printf '%s %s: %s\n' "$(printf '%s' "$line" | stamp_of)" "$(basename "$f")" "$line"
        done
    done | sort | head -n 1
}

# Writes one probe's verdict block (claims, verdicts, first evidence lines) as Markdown.
probe_summary() {
    name=$1
    out="$SESSION_DIR/$name.out"
    printf '### %s\n\n' "$name"
    if [ ! -f "$out" ]; then
        printf 'Not started.\n\n'
        return
    fi
    case " $KILLED " in *" $name "*) printf '**Stopped by the driver before it ended.**\n\n' ;; esac
    if grep -q '^VERDICT: ' "$out"; then
        awk '
            /^CLAIM [0-9]+ / { sub(/^CLAIM [0-9]+ /, ""); printf "- %s\n", $0; claim = 1; shown = 0; next }
            /^VERDICT: / { printf "\n**%s**\n", $0; claim = 0; next }
            claim && /^  / && shown < 4 { sub(/^ +/, ""); printf "  - `%s`\n", $0; shown++; next }
            /^$/ { claim = 0 }
        ' "$out"
    else
        printf 'No verdict (the probe did not reach its end).\n'
    fi
    printf '\n- Output: `%s`\n\n' "$name.out"
}

# Asks for the word that allows a session to disturb the machine or TWS: `--confirm <word>`, or
# the word typed at a terminal.
confirm() {
    word=$1
    given=$2
    [ "$given" = "$word" ] && return 0
    if [ -z "$given" ] && [ -t 0 ]; then
        printf 'Type %s to go on: ' "$word"
        read -r answer
        [ "$answer" = "$word" ] && return 0
    fi
    echo "REFUSED: not confirmed; type $word at the prompt or pass --confirm $word" >&2
    exit 3
}

# Fails when any file under the session folder holds an account code.
account_scan() {
    hits=$(grep -rlE 'DU[0-9]{5,}' "$SESSION_DIR" 2>/dev/null)
    if [ -n "$hits" ]; then
        log "WARNING: account-shaped text in: $hits"
        return 1
    fi
    log "account scan: no account code in any session file"
    return 0
}
