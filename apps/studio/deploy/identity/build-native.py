#!/usr/bin/env python3
"""Build the pinned headless Zitadel archive with a loopback-only, shared-port listener.

Uses upstream's pinned Nx build (including generated protobuf/static artifacts).
No service is started, no database connection or credential creation is performed.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import urllib.request

REVISION = "bd0b1718c110e4262b4f78d43b8192f242525787"
VERSION = "4.20.0-system.3"
SOURCE_SHA256 = "88d1859b959217ca3300dfdb4662e536aecbd3cee79034e9da7134e9dbcd4730"
BEFORE = 'lc.Listen(ctx, "tcp", fmt.Sprintf(":%d", port))'
AFTER = 'lc.Listen(ctx, "tcp", fmt.Sprintf("127.0.0.1:%d", port))'
# The listener of upstream's integration build (internal/net/start_port_integration.go)
# in the regular build: SO_REUSEPORT lets the next identity process bind the port while
# the serving one still answers, so an update starts it beside the old one.
SHARED_PORT_FILE = "internal/net/start_port.go"
SHARED_PORT_BEFORE = """//go:build !integration

package net

import (
	"net"
)

func ListenConfig() *net.ListenConfig {
	return &net.ListenConfig{}
}
"""
SHARED_PORT_AFTER = """//go:build !integration

package net

import (
	"net"
	"syscall"

	"golang.org/x/sys/unix"
)

func ListenConfig() *net.ListenConfig {
	return &net.ListenConfig{
		Control: reusePort,
	}
}

func reusePort(network, address string, conn syscall.RawConn) error {
	return conn.Control(func(descriptor uintptr) {
		err := syscall.SetsockoptInt(int(descriptor), syscall.SOL_SOCKET, unix.SO_REUSEPORT, 1)
		if err != nil {
			panic(err)
		}
	})
}
"""
# The REST gateway calls its own gRPC server. Upstream dials localhost:<port>, which on a
# shared port can reach the other identity process and fail when that one stops. These
# make the gateway reach its own process through an in-memory listener instead.
SELF_FILE = "internal/net/self.go"
SELF_SOURCE = """package net

import "google.golang.org/grpc/test/bufconn"

// Self is this process's own in-memory listener. The gRPC gateway reaches the gRPC
// server of its own process through it, never another process sharing the TCP port.
var Self = bufconn.Listen(1 << 20)
"""
SELF_EDITS = (
    ("cmd/start/start.go", """			errCh <- http1Server.Serve(lis)
		}
	}()
""", """			errCh <- http1Server.Serve(lis)
		}
	}()
	go func() {
		if tlsConfig != nil {
			errCh <- http1Server.ServeTLS(net.Self, "", "")
		} else {
			errCh <- http1Server.Serve(net.Self)
		}
	}()
"""),
    ("internal/api/grpc/server/gateway.go", """	"fmt"
	"net/http"
""", """	"fmt"
	"net"
	"net/http"
"""),
    ("internal/api/grpc/server/gateway.go", """	http_mw "github.com/zitadel/zitadel/internal/api/http/middleware"
)
""", """	http_mw "github.com/zitadel/zitadel/internal/api/http/middleware"
	zitadel_net "github.com/zitadel/zitadel/internal/net"
)
"""),
    ("internal/api/grpc/server/gateway.go", """	conn, err := grpc.Dial(endpoint, opts...)
""", """	opts = append(opts, grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
		return zitadel_net.Self.DialContext(ctx)
	}))
	conn, err := grpc.Dial(endpoint, opts...)
"""),
)


def patch_listener(root: Path) -> None:
    path = root / "cmd/start/start.go"
    source = path.read_text()
    if source.count(AFTER) == 1 and BEFORE not in source:
        return
    if source.count(BEFORE) != 1:
        raise ValueError("pinned upstream listener changed; refusing an unverified patch")
    path.write_text(source.replace(BEFORE, AFTER))


def patch_shared_port(root: Path) -> None:
    """Apply every shared-port patch exactly once; refuse any upstream drift."""
    path = root / SHARED_PORT_FILE
    if path.read_text() != SHARED_PORT_AFTER:
        if path.read_text() != SHARED_PORT_BEFORE:
            raise ValueError("pinned upstream listener configuration changed; refusing an unverified patch")
        path.write_text(SHARED_PORT_AFTER)
    self_path = root / SELF_FILE
    if not self_path.exists():
        self_path.write_text(SELF_SOURCE)
    elif self_path.read_text() != SELF_SOURCE:
        raise ValueError("pinned upstream already has an in-memory listener; refusing an unverified patch")
    for relative, before, after in SELF_EDITS:
        path = root / relative
        source = path.read_text()
        if source.count(after) == 1:
            continue
        if source.count(before) != 1:
            raise ValueError("pinned upstream gateway or listener changed; refusing an unverified patch")
        path.write_text(source.replace(before, after))


def shared_port_patch_sha256() -> str:
    parts = [SHARED_PORT_BEFORE, SHARED_PORT_AFTER, SELF_SOURCE] + [part for edit in SELF_EDITS for part in edit]
    return hashlib.sha256("\n".join(parts).encode()).hexdigest()


def patch_sha256(before: str, after: str) -> str:
    return hashlib.sha256((before + "\n" + after).encode()).hexdigest()


def build_environments(environment: dict, host_os: str, host_arch: str) -> tuple[dict, dict, str, str]:
    target_os = environment.get("GOOS", host_os)
    target_arch = environment.get("GOARCH", host_arch)
    if target_os not in ("darwin", "linux") or target_arch not in ("arm64", "amd64"):
        raise ValueError("native identity supports Darwin/Linux arm64/amd64 targets")
    host = {key: value for key, value in environment.items() if key not in ("GOOS", "GOARCH")}
    target = host | {"GOOS": target_os, "GOARCH": target_arch, "CGO_ENABLED": "0"}
    return host, target, target_os, target_arch


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    work = args.work_dir.resolve()
    work.mkdir(parents=True, exist_ok=True)
    source = work / "source.tar.gz"
    if not source.exists():
        urllib.request.urlretrieve(f"https://codeload.github.com/gethamster/oss-zitadel/tar.gz/{REVISION}", source)
    if hashlib.sha256(source.read_bytes()).hexdigest() != SOURCE_SHA256:
        raise ValueError("pinned Zitadel source archive checksum mismatch")
    root = work / f"oss-zitadel-{REVISION}"
    if not root.exists():
        with tarfile.open(source) as archive:
            archive.extractall(work, filter="data")
    patch_listener(root)
    patch_shared_port(root)
    environment = os.environ | {"GOCACHE": str(work / "go-cache"), "GOMODCACHE": str(work / "go-modules"),
        "npm_config_cache": str(work / "npm-cache"), "NX_DAEMON": "false", "NX_NO_CLOUD": "true"}
    probe = {key: value for key, value in environment.items() if key not in ("GOOS", "GOARCH")}
    host_os = subprocess.check_output(["go", "env", "GOOS"], text=True, env=probe).strip()
    host_arch = subprocess.check_output(["go", "env", "GOARCH"], text=True, env=probe).strip()
    host_environment, target_environment, system, architecture = build_environments(environment, host_os, host_arch)
    # Protobuf plugins and Nx generators execute on the build host. Target GOOS/
    # GOARCH must reach only the final compiler, never those executable generators.
    for command in (["pnpm", "install", "--frozen-lockfile", "--store-dir", str(work / "pnpm-store")], ["pnpm", "nx", "run", "@zitadel/api:build"]):
        subprocess.run(command, cwd=root, env=host_environment, check=True)
    if (system, architecture) != (host_os, host_arch):
        target_binary = root / f".artifacts/bin/{system}/{architecture}/zitadel.local"
        target_binary.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["go", "build", "-o", str(target_binary), "-ldflags=-s -w"], cwd=root, env=target_environment, check=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    binary = output / "bin/zitadel"
    binary.parent.mkdir(exist_ok=True)
    shutil.copy2(root / f".artifacts/bin/{system}/{architecture}/zitadel.local", binary)
    receipt = {"version": VERSION, "upstreamCommit": REVISION, "sourceSha256": SOURCE_SHA256,
        "loopbackOnly": True, "listenerPatchSha256": patch_sha256(BEFORE, AFTER),
        "sharedPort": True, "sharedPortPatchSha256": shared_port_patch_sha256(),
        "binarySha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "platform": {"os": system, "architecture": architecture}}
    (output / "identity-build.json").write_text(json.dumps(receipt, indent=2) + "\n")
    shutil.copy2(root / "LICENSE", output / "LICENSE")
    shutil.copy2(Path(__file__).with_name("run.py"), output / "bin/run.py")
    # run.py reads the one pin, this file's, from here inside the archive.
    (output / "bin/identity-pin.json").write_text(json.dumps({"version": VERSION, "revision": REVISION}) + "\n")
    shutil.copy2(Path(__file__).with_name("authorization.py"), output / "bin/authorization.py")
    if not (output / "bin/identity-pin.json").is_file():
        raise ValueError("the identity archive must carry bin/identity-pin.json, which run.py reads")
    archive_path = output.parent / f"system-zitadel-{system}-{'x86_64' if architecture == 'amd64' else architecture}.tar.gz"
    with tarfile.open(archive_path, "w:gz") as archive:
        for path in sorted(output.rglob("*")):
            if path.is_file():
                archive.add(path, arcname=str(path.relative_to(output)), recursive=False)
    print(json.dumps({"archive": str(archive_path), "sha256": hashlib.sha256(archive_path.read_bytes()).hexdigest(),
        "bytes": archive_path.stat().st_size, "sourceCommit": REVISION, "loopbackOnly": True, "sharedPort": True}))


if __name__ == "__main__":
    main()
