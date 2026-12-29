# shellcheck shell=bash disable=SC2154,SC2034
wifi_power() {
    if [[ $wifi == echo ]]; then
        printf '[simulation] networksetup -setairportpower <Wi-Fi device> %s\n' "$1"
        return
    fi
    networksetup -setairportpower "$wifi_device" "$1"
    case "$1" in
        on) networksetup -getairportpower "$wifi_device" | grep -q ': On$' ;;
        off) networksetup -getairportpower "$wifi_device" | grep -q ': Off$' ;;
    esac
}

restore_wifi() {
    if (( wifi_needs_restore )); then
        if wifi_power on; then
            wifi_needs_restore=0
        else
            echo "Wi-Fi restore failed. Turn Wi-Fi on in Control Center." >&2
            return 1
        fi
    fi
}

internet_up() {
    nc -z -G 1 1.1.1.1 443 >/dev/null 2>&1 || nc -z -G 1 8.8.8.8 443 >/dev/null 2>&1
}
