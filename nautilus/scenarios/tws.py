"""The paper account guard and an independent reader of TWS orders, positions, and account values.

It speaks the text protocol of server versions 100 to 200, so it shares no code with the adapter.
A connection asks for version 178 unless a request needs a later one.
"""

import os
import re
import socket
import struct
import time

HOST = "127.0.0.1"
PAPER_PORTS = (7497, 4002)
READER_CLIENT_ID = 950
ACCOUNT_KEYS = ("CashBalance", "NetLiquidation", "AccruedCash")
# The first server version whose executions request takes a number of days
EXECUTION_DAYS_VERSION = 200


def port():
    value = os.environ.get("TWS_PORT", "7497")
    if value not in map(str, PAPER_PORTS):
        raise SystemExit("TWS_PORT must be a paper port: 7497 (TWS) or 4002 (Gateway)")
    return int(value)


class NoEnd(SystemExit):
    """TWS sent no end marker for a request."""


def account():
    value = os.environ.get("TWS_ACCOUNT", "")
    if not re.fullmatch(r"DU[0-9]+", value):
        raise SystemExit("Set TWS_ACCOUNT to the code of your paper account")
    return value


class Tws:
    """One API connection, open only when TWS manages exactly the configured paper account."""

    def __init__(self, client_id=READER_CLIENT_ID, max_version=178):
        self.account = account()
        self.sock = socket.create_connection((HOST, port()), timeout=10)
        self.sock.sendall(b"API\0")
        self._send_frame(f"v100..{max_version}".encode())
        self.receive()
        self.send("71", "2", str(client_id), "")
        managed = ready = False
        deadline = time.monotonic() + 20
        while not (managed and ready):
            if time.monotonic() > deadline:
                raise SystemExit("TWS sent no complete handshake")
            fields = self.receive()
            if fields[0] == "15":
                if [code for code in fields[2].split(",") if code] != [self.account]:
                    raise SystemExit("TWS does not manage exactly the configured paper account")
                managed = True
            elif fields[0] == "9":
                ready = True

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.sock.close()

    def _read_exact(self, size):
        data = bytearray()
        while len(data) < size:
            chunk = self.sock.recv(size - len(data))
            if not chunk:
                raise RuntimeError("TWS closed the connection")
            data.extend(chunk)
        return bytes(data)

    def receive(self):
        size = struct.unpack(">I", self._read_exact(4))[0]
        if size > 4_000_000:
            raise RuntimeError("TWS sent a frame of unexpected length")
        return [
            field.decode(errors="replace") for field in self._read_exact(size).split(b"\0")[:-1]
        ]

    def _send_frame(self, frame):
        self.sock.sendall(struct.pack(">I", len(frame)) + frame)

    def send(self, *fields):
        self._send_frame(("\0".join(fields) + "\0").encode())

    def until(self, end_id, timeout=30):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            fields = self.receive()
            if fields[0] == end_id:
                return
            yield fields
        raise NoEnd(f"TWS sent no end marker {end_id}")

    def open_orders(self):
        """Returns the open orders of every API client and of TWS itself (request 16)."""
        self.send("16", "1")
        orders = []
        for fields in self.until("53"):
            if fields[0] == "5":
                orders.append(
                    {
                        "order_id": fields[1],
                        "symbol": fields[3],
                        "action": fields[13],
                        "quantity": fields[14],
                        "type": fields[15],
                        "limit_price": fields[16],
                        "client_id": fields[24],
                    }
                )
        return orders

    def positions(self):
        """Returns {(symbol, security type, currency): quantity} of the non-zero positions."""
        self.send("61", "1")
        rows = {}
        for fields in self.until("62"):
            if fields[0] == "61" and float(fields[14]) != 0:
                rows[(fields[4], fields[5], fields[11])] = float(fields[14])
        self.send("64", "1")
        return rows

    def net_executed(self, symbol, currency):
        """Returns the signed quantity that today's executions of all clients add up to."""
        self.send("7", "3", "1", "0", "", "", "", "", "", "")
        return sum(
            float(fields[19]) * (1 if fields[18] == "BOT" else -1)
            for fields in self.until("55")
            if fields[0] == "11" and (fields[4], fields[11]) == (symbol, currency)
        )

    def position_rows(self):
        """Returns each position row, flat ones included, with its contract."""
        self.send("61", "1")
        rows = [
            {
                "contract_id": int(fields[3]),
                "symbol": fields[4],
                "security_type": fields[5],
                "currency": fields[11],
                "local_symbol": fields[12],
                "quantity": float(fields[14]),
            }
            for fields in self.until("62")
            if fields[0] == "61"
        ]
        self.send("64", "1")
        return rows

    def executions(self, days=0, timeout=30):
        """Returns the executions of all clients as {execution ID: execution}: those of today,
        and with `days` also of that many days before it. `None` when TWS ends no such reply.

        Each carries the commission of its commission report, or `None` without one. `days` needs
        a connection of server version `EXECUTION_DAYS_VERSION`.
        """
        # Number of days, the current one included, then the number of single days
        earlier = (str(days + 1), "0") if days else ()
        self.send("7", "3", "1", "0", "", "", "", "", "", "", *earlier)
        executions = {}
        commissions = {}
        self.sock.settimeout(timeout)
        try:
            for fields in self.until("55", timeout):
                if fields[0] == "11":
                    executions[fields[14]] = {
                        "contract_id": int(fields[3]),
                        "symbol": fields[4],
                        "security_type": fields[5],
                        "currency": fields[11],
                        "local_symbol": fields[12],
                        "quantity": float(fields[19]) * (1 if fields[18] == "BOT" else -1),
                        "price": float(fields[20]),
                        "perm_id": int(fields[21]),
                        "client_id": fields[22],
                    }
                elif fields[0] == "59":
                    commissions[fields[2]] = float(fields[3])
                elif fields[0] == "4" and fields[1] == "1":
                    print(f"TWS answered the executions request with {fields[2]}: {fields[3]}")
        except (NoEnd, TimeoutError):
            if not days:
                raise
            print(f"TWS sent {len(executions)} executions and no end for {days} days back")
            return None
        for execution_id, execution in executions.items():
            execution["commission"] = commissions.get(execution_id)
        return executions

    def listed_orders(self):
        """Returns the permanent IDs of the orders TWS lists, open and completed, of all clients."""
        self.send("16", "1")
        listed = {int(fields[25]) for fields in self.until("53") if fields[0] == "5"}
        # Completed orders of the API and of TWS itself
        self.send("99", "0")
        listed |= {int(fields[23]) for fields in self.until("102") if fields[0] == "101"}
        return listed

    def contracts(self, security_type, symbol, exchange, expiry=""):
        """Returns the contracts TWS lists for a description, unexpired ones only."""
        contract = ("0", symbol, security_type, expiry, "0", "", "", exchange, "", "USD")
        # Local symbol, trading class, include expired, security ID type and ID, and issuer ID
        self.send("9", "8", "1", *contract, "", "", "0", "", "", "")
        rows = []
        for fields in self.until("52"):
            if fields[0] == "4" and fields[2] == "1":
                raise RuntimeError(f"TWS refused the contract request: {fields[3:5]}")
            if fields[0] == "10":
                rows.append(
                    {
                        "expiry": fields[4].split(" ")[0],
                        "local_symbol": fields[9],
                        "trading_class": fields[11],
                        "contract_id": int(fields[12]),
                    }
                )
        return rows

    def account_values(self):
        """Returns {(key, currency): value} of the account download.

        `NetLiquidation` comes once, in the base currency of the account.
        """
        values = {}
        self.send("6", "2", "1", self.account)
        for fields in self.until("54"):
            if fields[0] == "6":
                key = fields[2].removeprefix("$LEDGER-")
                summary = key == fields[2]
                if key in ACCOUNT_KEYS and summary == (key == "NetLiquidation"):
                    values[(key, fields[4])] = fields[3]
        self.send("6", "2", "0", self.account)
        return values

    def cancel_order(self, order_id):
        self.send("4", "1", str(order_id), "")


def open_orders():
    with Tws() as tws:
        return tws.open_orders()


def position_rows():
    with Tws() as tws:
        return tws.position_rows()


def executions(days=0):
    with Tws(max_version=EXECUTION_DAYS_VERSION if days else 178) as tws:
        return tws.executions(days)


def listed_orders():
    with Tws() as tws:
        return tws.listed_orders()


def net_executed(symbol, currency):
    with Tws() as tws:
        return tws.net_executed(symbol, currency)
