#!/usr/bin/env bash
# Keeps Wi-Fi from staying off after an unattended outage session, whatever happens to the
# driver. run_outage_session.sh starts it first, detached with nohup:
#
#   outage_watchdog.sh <interface> <driver pid> <deadline epoch> <session dir> <dry run 0|1>
#
# Every 5 s it checks, and turns Wi-Fi on (networksetup -setairportpower <if> on) when:
# - the deadline (the session's longest length plus a margin) has passed: unconditionally;
# - the driver's PID is gone (or now names another program) while Wi-Fi is not on;
# - the driver wrote <session dir>/driver.done while Wi-Fi is not on.
# It exits after any of these. SIGINT, SIGTERM and SIGHUP also turn Wi-Fi on before it exits.
# In a dry run it only logs the command, and reads the Wi-Fi state from the simulated-cut file
# <session dir>/dry-run-wifi-off (present = off), which it removes instead.

set -u

INTERFACE=$1
DRIVER_PID=$2
DEADLINE=$3
SESSION_DIR=$4
DRY_RUN=$5
LOG="$SESSION_DIR/watchdog.log"
SIMULATED="$SESSION_DIR/dry-run-wifi-off"
DONE="$SESSION_DIR/driver.done"

say() {
    printf '%s [watchdog] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$LOG"
}

wifi_state() {
    if [ "$DRY_RUN" = 1 ]; then
        if [ -e "$SIMULATED" ]; then echo Off; else echo On; fi
    else
        networksetup -getairportpower "$INTERFACE" 2>/dev/null | awk '{print $NF}'
    fi
}

turn_on() {
    reason=$1
    if [ "$DRY_RUN" = 1 ]; then
        say "DRY RUN: would run: networksetup -setairportpower $INTERFACE on ($reason)"
        rm -f "$SIMULATED"
        return
    fi
    tries=0
    while [ $tries -lt 12 ]; do
        say "networksetup -setairportpower $INTERFACE on ($reason, try $((tries + 1)))"
        networksetup -setairportpower "$INTERFACE" on >>"$LOG" 2>&1
        sleep 3
        if [ "$(wifi_state)" = On ]; then
            say "Wi-Fi is on"
            return
        fi
        tries=$((tries + 1))
        sleep 2
    done
    say "Wi-Fi still not on after 12 tries"
}

driver_alive() {
    kill -0 "$DRIVER_PID" 2>/dev/null || return 1
    ps -p "$DRIVER_PID" -o command= 2>/dev/null | grep -q 'run_outage_session'
}

on_signal() {
    say "signal received: turning Wi-Fi on and exiting"
    turn_on "watchdog signalled"
    exit 0
}
trap on_signal INT TERM HUP

caffeinate -i -w $$ >/dev/null 2>&1 &
say "started: interface $INTERFACE, driver pid $DRIVER_PID, deadline $(date -u -r "$DEADLINE" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -d "@$DEADLINE" +%Y-%m-%dT%H:%M:%SZ), dry run $DRY_RUN, Wi-Fi $(wifi_state)"

while :; do
    now=$(date -u +%s)
    if [ "$now" -ge "$DEADLINE" ]; then
        say "deadline reached (Wi-Fi $(wifi_state)): turning Wi-Fi on unconditionally"
        turn_on "deadline"
        exit 0
    fi
    if [ -e "$DONE" ]; then
        state=$(wifi_state)
        if [ "$state" != On ]; then
            say "driver finished but Wi-Fi is $state"
            turn_on "driver finished with Wi-Fi off"
        fi
        say "driver finished, Wi-Fi $(wifi_state): exiting"
        exit 0
    fi
    if ! driver_alive; then
        state=$(wifi_state)
        if [ "$state" != On ]; then
            say "driver pid $DRIVER_PID is gone while Wi-Fi is $state"
            turn_on "driver gone"
        else
            say "driver pid $DRIVER_PID is gone; Wi-Fi is on"
        fi
        exit 0
    fi
    sleep 5 &
    wait $!
done
