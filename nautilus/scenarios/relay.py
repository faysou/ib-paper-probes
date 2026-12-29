"""TCP relays between the node and TWS.

`Relay` can be muted, cut, and restored by a step. `AimRelay` holds chosen requests of a starting
node until an action is done, so that the action lands between two of the node's startup reads.
"""

import socket
import threading
import time

# TWS words its 10147 reply this way, whatever the protocol version
NOT_FOUND = b"that needs to be cancelled is not found"


class Relay:
    def __init__(self, host, port):
        self.target = (host, port)
        self.server = socket.create_server(("127.0.0.1", 0))
        self.port = self.server.getsockname()[1]
        self.muted = False
        self.down = False
        # How often TWS answered a cancel with 10147
        self.not_found = 0
        self.connections = []
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                node, _ = self.server.accept()
            except OSError:
                return
            if self.down:
                node.close()
                continue
            upstream = socket.create_connection(self.target)
            self.connections.append((node, upstream))
            for source, sink, from_tws in ((node, upstream, False), (upstream, node, True)):
                threading.Thread(
                    target=self.forward, args=(source, sink, from_tws), daemon=True
                ).start()

    def forward(self, source, sink, from_tws):
        # A reply text can arrive split over two reads
        tail = b""
        try:
            while data := source.recv(65536):
                if from_tws:
                    seen = tail + data
                    self.not_found += seen.count(NOT_FOUND)
                    tail = seen[-(len(NOT_FOUND) - 1) :]
                    if self.muted:
                        continue
                sink.sendall(data)
        except OSError:
            pass
        close(source)
        close(sink)

    def mute(self):
        """Keeps back everything TWS sends, while what the node sends still reaches TWS."""
        self.muted = True

    def cut(self):
        """Closes the node's connections and refuses new ones."""
        self.down = True
        for node, upstream in self.connections:
            close(node)
            close(upstream)
        self.connections = []

    def restore(self):
        self.muted = False
        self.down = False


# Message IDs of server version 201 and later: a 4-byte integer, plus 200 for protobuf messages
PROTOBUF_OFFSET = 200
EXECUTIONS, OPEN_ORDERS, ALL_OPEN_ORDERS, POSITIONS = 7, 5, 16, 61
PNL, COMPLETED_ORDERS = 92, 99
POSITION_END, OPEN_ORDER_END, EXECUTION_END, COMPLETED_END = 62, 53, 55, 102
REQUESTS = {
    EXECUTIONS: "executions",
    OPEN_ORDERS: "open orders",
    ALL_OPEN_ORDERS: "all open orders",
    POSITIONS: "positions",
    COMPLETED_ORDERS: "completed orders",
}
REPLY_ENDS = {
    POSITION_END: "positions end",
    OPEN_ORDER_END: "open orders end",
    EXECUTION_END: "executions end",
    COMPLETED_END: "completed orders end",
}
# A node waits 30 s for a reply, so a request is never held as long
LONGEST_HOLD = 22


class Aim:
    """Where in a node's startup an action lands.

    It counts from the node's PnL subscription, which ends the connection of the execution client,
    so that the reads of the connection itself are left alone.
    """

    def __init__(self, action, hold=(), arm=(), wait=()):
        # What makes the fill; it returns once TWS shows it
        self.action = action
        # Requests kept back until the action returns
        self.hold = frozenset(hold)
        # Replies that must have reached the node before a request is kept back
        self.arm = frozenset(arm)
        # Replies that must have reached the node before the action starts
        self.wait = frozenset(wait)


class AimRelay(Relay):
    def __init__(self, host, port, aim):
        self.aim = aim
        self.lock = threading.Lock()
        self.started = None
        self.seen = set()
        self.held = []
        self.fired = self.released = False
        # (seconds since the connection ended, text) of every read and of the aim itself
        self.trace = []
        # What the action returned, or the error it raised
        self.result = self.error = None
        super().__init__(host, port)

    def note(self, text):
        self.trace.append((time.monotonic() - self.started, text))

    def forward(self, source, sink, from_tws):
        reader = source.makefile("rb")
        try:
            if not from_tws:
                sink.sendall(read(reader, 4))  # "API" and its NUL
            sink.sendall(frame(read_frame(reader)))  # The version handshake
            while True:
                body = read_frame(reader)
                code = int.from_bytes(body[:4], "big")
                kind = code - PROTOBUF_OFFSET if code > PROTOBUF_OFFSET else code
                with self.lock:
                    if not self.keeps_back(kind, body, sink, from_tws):
                        sink.sendall(frame(body))
                    self.fire()
        except (OSError, EOFError):
            pass
        close(source)
        close(sink)

    def keeps_back(self, kind, body, sink, from_tws):
        if self.started is None:
            if not from_tws and kind == PNL:
                self.started = time.monotonic()
            return False
        if from_tws:
            if kind in REPLY_ENDS and kind not in self.seen:
                self.seen.add(kind)
                self.note(f"<- {REPLY_ENDS[kind]}")
            return False
        if kind not in REQUESTS:
            return False
        keeps = kind in self.aim.hold and self.aim.arm <= self.seen and not self.released
        self.note(f"-> {REQUESTS[kind]}" + (" (held)" if keeps else ""))
        if keeps:
            self.held.append((sink, frame(body)))
        return keeps

    def fire(self):
        if self.fired or self.started is None or not self.aim.wait <= self.seen:
            return
        if self.aim.hold and not self.held:
            return
        self.fired = True
        self.note("action starts")
        threading.Thread(target=self.act, daemon=True).start()

    def act(self):
        limit = threading.Timer(LONGEST_HOLD, self.release)
        limit.start()
        try:
            self.result = self.aim.action()
            self.note("action done")
            # Let what TWS sends the node about the fill arrive first
            time.sleep(1)
        except Exception as error:
            self.error = f"{type(error).__name__}: {error}"
        finally:
            limit.cancel()
            self.release()

    def release(self):
        with self.lock:
            if self.released:
                return
            self.released = True
            if self.held:
                self.note("held requests released")
            for sink, data in self.held:
                try:
                    sink.sendall(data)
                except OSError:
                    pass
            self.held = []


def read(reader, size):
    data = reader.read(size)
    if len(data) < size:
        raise EOFError
    return data


def read_frame(reader):
    return read(reader, int.from_bytes(read(reader, 4), "big"))


def frame(body):
    return len(body).to_bytes(4, "big") + body


def close(end):
    try:
        end.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass
    end.close()
