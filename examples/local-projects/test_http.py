#!/usr/bin/env python3
"""Native executable HTTP acceptance; no providers, containers, or network writes."""
import argparse
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time


def get(port, method, path, body=None):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=6)
    connection.request(method, path, body=body)
    response = connection.getresponse()
    result = response.status, response.read().decode()
    connection.close()
    return result


def start(binary, data):
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    environment = dict(os.environ, LISTEN_ADDR=f"127.0.0.1:{port}", SQLITE_PATH=str(data), BUILT_COMMIT="tested-commit", IMAGE_DIGEST="sha256:tested-image")
    process = subprocess.Popen([str(binary)], env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    for _ in range(100):
        if process.poll() is not None:
            raise RuntimeError(process.stderr.read().decode())
        try:
            if get(port, "GET", "/healthz")[0] == 200:
                return process, port
        except OSError:
            time.sleep(0.02)
    process.terminate()
    process.wait(timeout=6)
    raise RuntimeError("Application did not become healthy")


def stop(process):
    process.terminate()
    process.wait(timeout=6)
    process.stderr.close()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        for app in ("hello", "calculator", "notes"):
            data = Path(directory) / f"{app}.sqlite"
            process, port = start(args.bin_dir / app, data)
            try:
                identity = json.loads(get(port, "GET", "/identity")[1])
                assert identity["project"] == app
                assert identity["built_commit"] == "tested-commit"
                assert identity["image_digest"] == "sha256:tested-image"
                assert get(port, "GET", "/missing")[0] == 404
                if app == "hello":
                    assert "Hello from Local" in get(port, "GET", "/")[1]
                elif app == "calculator":
                    assert get(port, "GET", "/calculate?a=2&b=3") == (200, "5\n")
                    assert get(port, "GET", "/calculate?a=bad&b=3")[0] == 400
                else:
                    assert get(port, "POST", "/notes", "first note <img>")[0] == 201
                    assert "first note &lt;img&gt;" in get(port, "GET", "/notes")[1]
                    assert get(port, "POST", "/notes", "x" * 4097)[0] == 400
                with socket.create_connection(("127.0.0.1", port), timeout=6) as client:
                    client.sendall(b"POST /notes HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n")
                    response = b""
                    while b"\r\n" not in response:
                        chunk = client.recv(4096)
                        assert chunk, "response ended before status line"
                        response += chunk
                    assert b"400 Bad Request" in response
            finally:
                stop(process)
            if app == "notes":
                process, port = start(args.bin_dir / app, data)
                try:
                    assert "first note &lt;img&gt;" in get(port, "GET", "/notes")[1]
                finally:
                    stop(process)
            print(f"{app}: HTTP, health, identity, validation passed")


if __name__ == "__main__":
    main()
