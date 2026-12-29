import queue
import socket
import sys
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scenarios"))

from relay import (  # noqa: E402
    EXECUTIONS,
    OPEN_ORDERS,
    PNL,
    POSITION_END,
    POSITIONS,
    PROTOBUF_OFFSET,
    Aim,
    AimRelay,
    frame,
    read,
    read_frame,
)

CONTRACT_DATA = 9
# Long enough for a loaded host; a passing test does not wait it out
DEADLINE = 10


def message(kind):
    return frame(kind.to_bytes(4, "big"))


class FakeTws:
    """Records the request kinds that reach it, and ends each positions request."""

    def __init__(self):
        self.server = socket.create_server(("127.0.0.1", 0))
        self.port = self.server.getsockname()[1]
        self.received = queue.Queue()
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def serve(self):
        connection, _ = self.server.accept()
        self.server.close()
        reader = connection.makefile("rb")
        read(reader, 4)
        read_frame(reader)
        connection.sendall(frame(b"228\0"))
        try:
            while True:
                code = int.from_bytes(read_frame(reader)[:4], "big")
                self.received.put(code)
                if code == POSITIONS:
                    connection.sendall(message(POSITION_END))
        except (OSError, EOFError):
            pass
        reader.close()
        connection.close()


class Hold(unittest.TestCase):
    def test_the_reads_after_positions_wait_for_the_action(self):
        tws = FakeTws()
        done = threading.Event()
        started = threading.Event()

        def action():
            started.set()
            done.wait(DEADLINE)

        relay = AimRelay(
            "127.0.0.1",
            tws.port,
            Aim(action, hold=(EXECUTIONS, OPEN_ORDERS), arm=(POSITION_END,)),
        )
        node = socket.create_connection(("127.0.0.1", relay.port), timeout=DEADLINE)
        reader = node.makefile("rb")

        def hang_up():
            reader.close()
            node.close()
            tws.thread.join(DEADLINE)
            relay.server.close()

        self.addCleanup(hang_up)
        node.sendall(b"API\0" + frame(b"v100..228"))
        read_frame(reader)

        def sent():
            return tws.received.get(timeout=DEADLINE)

        # Before the PnL subscription nothing is held, and nothing arms the aim
        node.sendall(message(EXECUTIONS) + message(PNL) + message(POSITIONS))
        self.assertEqual([sent(), sent(), sent()], [EXECUTIONS, PNL, POSITIONS])
        read_frame(reader)

        # A protobuf request is held by the same kind, and other requests pass it
        node.sendall(message(PROTOBUF_OFFSET + OPEN_ORDERS) + message(EXECUTIONS))
        node.sendall(message(CONTRACT_DATA))
        self.assertEqual(sent(), CONTRACT_DATA)
        self.assertTrue(started.wait(DEADLINE))
        done.set()
        self.assertEqual([sent(), sent()], [PROTOBUF_OFFSET + OPEN_ORDERS, EXECUTIONS])
        self.assertIsNone(relay.error)
