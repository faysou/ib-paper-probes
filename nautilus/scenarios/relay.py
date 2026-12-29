"""A TCP relay between the node and TWS that a step can mute, cut, and restore."""

import socket
import threading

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


def close(end):
    try:
        end.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass
    end.close()
