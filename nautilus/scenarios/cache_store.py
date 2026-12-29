"""A throwaway Redis in Docker, so that a restarted node finds the cache of the run before it.

It keeps nothing on disk: the cache holds the account code. Its container is removed at the end.
"""

import socket
import subprocess
import time

IMAGE = "public.ecr.aws/docker/library/redis:latest"
STARTED = {}


def docker(*args):
    run = subprocess.run(["docker", *args], capture_output=True, text=True)
    if run.returncode:
        raise SystemExit(f"docker {args[0]} failed: {run.stderr.strip()}")
    return run.stdout.strip()


def answers(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=1) as connection:
            connection.sendall(b"PING\r\n")
            return connection.recv(16).startswith(b"+PONG")
    except OSError:
        return False


def start():
    container = docker(
        "run",
        "--rm",
        "--detach",
        "--publish",
        "127.0.0.1::6379",
        IMAGE,
        "redis-server",
        "--save",
        "",
        "--appendonly",
        "no",
    )
    STARTED["container"] = container
    STARTED["port"] = int(docker("port", container, "6379/tcp").splitlines()[0].rsplit(":", 1)[1])
    deadline = time.monotonic() + 20
    while not answers(STARTED["port"]):
        if time.monotonic() > deadline:
            raise SystemExit("The cache database did not start")
        time.sleep(0.5)


def port():
    return STARTED["port"]


def stop():
    container = STARTED.pop("container", None)
    if container:
        docker("stop", "--time", "1", container)
