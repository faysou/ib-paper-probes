# shellcheck shell=bash disable=SC2154,SC2034
redact() {
    # Keep request IDs and types; drop byte arrays that can contain account identifiers.
    awk '
        BEGIN {
            account = ENVIRON["TWS_ACCOUNT"]
            orders[3] = "place-order"; orders[4] = "cancel-order"
            orders[5] = "open-orders"; orders[7] = "executions"
            orders[8] = "order-ids"; orders[15] = "auto-open-orders"
            orders[16] = "all-open-orders"; orders[58] = "global-cancel"
            orders[99] = "completed-orders"
            orders[62] = "account-summary"
        }
        function varint(    value, scale, byte) {
            value = 0
            scale = 1
            do {
                byte = bytes[pos++] + 0
                value += (byte % 128) * scale
                scale *= 128
            } while (byte >= 128 && pos <= size)
            return value
        }
        /: -> \[/ {
            frame = $0
            sub(/^.*: -> \[/, "", frame)
            sub(/\].*$/, "", frame)
            size = split(frame, bytes, ", ")
            code = bytes[1] * 16777216 + bytes[2] * 65536 + bytes[3] * 256 + bytes[4] - 200
            # The account summary cancel is a text frame: message 63, then version and request ID
            if (code == 63 - 200) {
                pos = 5
                while (pos <= size && bytes[pos] != 0) pos++
                id = ""
                for (pos++; pos <= size && bytes[pos] != 0; pos++) id = id sprintf("%c", bytes[pos])
                printf "%s WIRE OUT account-summary-cancel req=%s\n", $1, id
                fflush()
                next
            }
            if (code in orders) {
                printf "%s WIRE OUT %s", $1, orders[code]
                pos = 5
                if ((code == 3 || code == 4 || code == 7 || code == 62) && bytes[pos] == 8) {
                    pos++
                    id = varint()
                    printf " %s=%.0f", ((code == 3 || code == 4) ? "order_id" : "req"), id
                }
                print ""
                fflush()
                next
            }
            if (code != 20 && code != 25 && code != 50 && code != 1 && code != 10 && code != 96) next
            pos = 5
            req = live = five = 0
            tick_end = ""
            while (pos <= size) {
                key = varint()
                field = int(key / 8)
                wire = key % 8
                if (wire == 0) {
                    value = varint()
                    if (field == 1) req = value
                    if (field == 9) live = value
                } else if (wire == 2) {
                    width = varint()
                    if (field == 4 && width == 6 && bytes[pos] == 53 && bytes[pos + 1] == 32) five = 1
                    if (code == 96 && field == 4 && width == 21) {
                        for (i = pos; i < pos + width; i++) tick_end = tick_end sprintf("%c", bytes[i])
                    }
                    pos += width
                } else if (wire == 1) {
                    pos += 8
                } else if (wire == 5) {
                    pos += 4
                } else {
                    break
                }
            }
            if (code == 20) kind = live ? "historical-live" : (five ? "historical-5s" : "historical-snapshot")
            if (code == 25) kind = "historical-cancel"
            if (code == 50) kind = "realtime"
            if (code == 1) kind = "quotes"
            if (code == 10) kind = "depth"
            if (code == 96) kind = "historical-ticks"
            printf "%s WIRE OUT %s req=%.0f", $1, kind, req
            if (tick_end ~ /^[0-9]+ [0-9][0-9]:[0-9][0-9]:[0-9][0-9] UTC$/) {
                printf " end=%s-%s-%sT%sZ", substr(tick_end, 1, 4), substr(tick_end, 5, 2), substr(tick_end, 7, 2), substr(tick_end, 10, 8)
            }
            print ""
            fflush()
            next
        }
        /: -> handshake:|: <- "/ { next }
        /execution answers no request:/ {
            print $1, "WIRE IN execution without request route"
            fflush()
            next
        }
        /<- protobuf msg_id=(11|59|63|64|96|97|98)$/ {
            stamp = $1
            id = $NF
            if (id == "msg_id=11" || id == "msg_id=59") {
                gsub(account, "DU***"); gsub(/DU[0-9]+/, "DU***"); print
            }
            print stamp, "WIRE IN protobuf " id
            fflush()
            next
        }
        /<- protobuf msg_id=/ && !/msg_id=(3|4|5|9|11|17|50|53|55|59|90|100|101|102|108)$/ { next }
        { gsub(account, "DU***"); gsub(/DU[0-9]+/, "DU***"); print; fflush() }
    '
}
