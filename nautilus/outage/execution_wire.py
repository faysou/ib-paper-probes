import asyncio
import os
import signal
import sys
from itertools import count
from pathlib import Path

from fill_sampler import (
    sample_fill_race,
)
from frames import (
    describe_frame,
    read_frame_body,
    utc_stamp,
)
from listing import (
    run_listings,
)


async def run_observer(command):
    sessions = count(1)
    connections = set()

    def accept(reader, writer):
        task = asyncio.create_task(relay_execution(next(sessions), reader, writer))
        connections.add(task)
        task.add_done_callback(connections.discard)

    stop_requested = False
    observer = None

    def stop():
        nonlocal stop_requested
        stop_requested = True
        if observer is not None and observer.returncode is None:
            observer.terminate()

    loop = asyncio.get_running_loop()
    for sig in (signal.SIGTERM, signal.SIGINT):
        loop.add_signal_handler(sig, stop)
    server = await asyncio.start_server(accept, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    sampler = None
    try:
        if os.getenv("FILL_RACE") == "1":
            directory = Path(command[command.index("--out-dir") + 1])
            sampler = asyncio.create_task(sample_fill_race(directory, os.environ["TWS_ACCOUNT"]))
        observer = await asyncio.create_subprocess_exec(*command, "--exec-port", str(port))
        if stop_requested:
            stop()
        status = await observer.wait()
        return status if status >= 0 else 128 - status
    finally:
        server.close()
        if sampler is not None:
            sampler.cancel()
            await asyncio.gather(sampler, return_exceptions=True)
        tasks = tuple(connections)
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await server.wait_closed()


async def relay_execution(session, observer_reader, observer_writer):
    upstream_writer = None
    pumps = []
    try:
        upstream_reader, upstream_writer = await asyncio.open_connection("127.0.0.1", 7497)
        log(session, "connected")
        pumps = [
            asyncio.create_task(relay_outbound(observer_reader, upstream_writer)),
            asyncio.create_task(relay_inbound(session, upstream_reader, observer_writer)),
        ]
        await asyncio.gather(*pumps)
    except (OSError, asyncio.IncompleteReadError, ValueError) as error:
        log(session, f"capture_error={type(error).__name__}")
    finally:
        for task in pumps:
            task.cancel()
        await asyncio.gather(*pumps, return_exceptions=True)
        observer_writer.close()
        if upstream_writer is not None:
            upstream_writer.close()
        log(session, "closed")


async def relay_outbound(reader, writer):
    while chunk := await reader.read(65536):
        writer.write(chunk)
        await writer.drain()
    writer.write_eof()


async def relay_inbound(session, reader, writer):
    # The first length-prefixed response is the version handshake and has no message ID
    for index in count(0):
        try:
            header = await reader.readexactly(4)
        except asyncio.IncompleteReadError as error:
            if error.partial:
                raise
            log(session, f"eof frames={max(0, index - 1)}")
            writer.write_eof()
            return
        body = await read_frame_body(reader, header)
        if index and (summary := describe_frame(body)):
            log(session, f"rx={index} {summary}")
        writer.write(header)
        writer.write(body)
        await writer.drain()


def log(session, message):
    print(f"{utc_stamp()} WIRE EXEC conn={session} {message}", flush=True)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--listings":
        sys.exit(asyncio.run(run_listings(Path(sys.argv[2]))))
    sys.exit(asyncio.run(run_observer(sys.argv[1:])))
