#!/usr/bin/env python3
"""Exercise a built web image without installing a JS runtime in the container."""

import http.client
import json
import re
import subprocess
import sys
import time


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


def request(port, path, method="GET", headers=None):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request(method, path, headers=headers or {})
        response = connection.getresponse()
        return response.status, dict(response.getheaders()), response.read()
    finally:
        connection.close()


def check(port):
    status, headers, html = request(port, "/")
    assert status == 200, status
    assert "text/html" in headers.get("content-type", ""), headers
    assert "no-cache" in headers.get("cache-control", ""), headers
    assert headers.get("x-content-type-options") == "nosniff", headers
    paths = re.findall(r'(?:src|href)="(/assets/[^\"]+)"', html.decode())
    assert any(path.endswith(".js") for path in paths), paths
    assert any(path.endswith(".css") for path in paths), paths
    for path in paths:
        status, headers, content = request(port, path)
        assert status == 200 and content, (path, status)
        assert "immutable" in headers.get("cache-control", ""), headers
        status, _, body = request(port, path, "HEAD")
        assert status == 200 and not body, (path, status)
        status, headers, compressed = request(
            port, path, headers={"Accept-Encoding": "gzip"}
        )
        assert status == 200, (path, status)
        assert headers.get("content-encoding") == "gzip", headers
        assert len(compressed) < len(content), path
    for path in [
        "/api/threads", "/v1/threads", "/assets/missing.js", "/.env",
        "/src/main.tsx", "/assets/../../etc/passwd",
        "/assets/%2e%2e/%2e%2e/etc/passwd",
    ]:
        status, _, _ = request(port, path)
        assert status == 404, (path, status)
    status, _, _ = request(port, "/", "POST")
    assert status == 405, status


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: scripts/check-web-image.py IMAGE")
    image = sys.argv[1]
    config = json.loads(docker("image", "inspect", image))[0]["Config"]
    assert config["User"] == "10001:10001", config["User"]
    assert config["Entrypoint"] == ["/usr/local/bin/system-web"], config
    docker(
        "run", "--rm", "--network", "none", "--entrypoint", "/bin/sh", image,
        "-ec", "for tool in node nodejs npm npx bun cargo rustc; do "
        "if command -v \"$tool\"; then exit 1; fi; done; "
        "test ! -d /app/node_modules; test ! -d /app/dist/node_modules",
    )
    container = docker(
        "run", "--detach", "--rm", "--read-only", "--cap-drop", "ALL",
        "--security-opt", "no-new-privileges", "--pids-limit", "64",
        "--memory", "128m", "--publish", "127.0.0.1::8080", image,
    )
    try:
        binding = docker("port", container, "8080/tcp")
        port = int(binding.rsplit(":", 1)[1])
        deadline = time.monotonic() + 15
        while True:
            try:
                status, _, _ = request(port, "/")
                if status == 200:
                    break
            except (OSError, http.client.HTTPException):
                pass
            if time.monotonic() >= deadline:
                raise RuntimeError("web image did not become ready")
            time.sleep(0.1)
        check(port)
        print("Web image passed: nonroot Rust runtime, static assets, gzip, "
              "HEAD, cache headers, denied paths, and no JS/build tools.")
    except Exception:
        print(docker("logs", container), file=sys.stderr)
        raise
    finally:
        docker("stop", "--time", "5", container)


if __name__ == "__main__":
    main()
