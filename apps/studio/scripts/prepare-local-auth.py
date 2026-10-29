#!/usr/bin/env python3
"""Prepare the local enrollment capability without displaying its value."""
from __future__ import annotations

import ipaddress
import os
from pathlib import Path
import secrets
import stat
import sys
from urllib.parse import urlsplit


def loopback(origin: str, bind: str) -> bool:
    try:
        public = urlsplit(origin)
        listener = urlsplit("http://" + bind)
        if public.hostname == "localhost":
            host = "localhost"
        else:
            address = ipaddress.ip_address(public.hostname)
            if not address.is_loopback:
                return False
            host = f"[{address.compressed}]" if address.version == 6 else str(address)
        default_port = {"http": 80, "https": 443}.get(public.scheme)
        port = public.port
        authority = host if port is None or port == default_port else f"{host}:{port}"
        return (
            default_port is not None
            and ipaddress.ip_address(listener.hostname).is_loopback
            and listener.port is not None
            and not any((public.username, public.password, public.path, public.query, public.fragment))
            and not any((listener.username, listener.password, listener.path, listener.query, listener.fragment))
            and origin == f"{public.scheme}://{authority}"
        )
    except (ValueError, TypeError):
        return False


def private_regular(path: Path) -> None:
    metadata = path.lstat()
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o077 or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
        raise ValueError("Local authentication requires a private regular file owned by this user.")


def setting(environment: dict[str, str], suffix: str, default: str | None = None) -> str | None:
    """Reads STUDIO_<suffix>, falling back to the legacy FOUNDRY_<suffix> (ADR 0008)."""
    return environment.get(f"STUDIO_{suffix}", environment.get(f"FOUNDRY_{suffix}", default))


def prepare(config_path: str, environment: dict[str, str]) -> Path | None:
    selected = setting(environment, "LOCAL_AUTH", "")
    if selected not in ("", "true", "1", "false", "0"):
        raise ValueError("STUDIO_LOCAL_AUTH must be true or false.")
    if selected in ("false", "0"):
        return None
    eligible = setting(environment, "FEDERATION_MODE", "off") in ("", "off") and loopback(
        setting(environment, "PUBLIC_ORIGIN", ""), setting(environment, "BIND", "127.0.0.1:17310")
    )
    if not eligible:
        if selected in ("true", "1"):
            raise ValueError("Local authentication requires an independent loopback installation.")
        return None
    config = Path(config_path)
    private_regular(config)
    directory = config.resolve().parent
    if directory.stat().st_mode & 0o077:
        raise ValueError("Local configuration must be stored in a private directory (0700).")
    supplied = setting(environment, "LOCAL_SETUP_TOKEN_FILE")
    path = Path(supplied) if supplied else directory / "studio-local-setup-token"
    if not path.is_absolute():
        raise ValueError("Local setup capability path must be absolute.")
    if supplied:
        private_regular(path)
    else:
        try:
            descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        except FileExistsError:
            pass
        else:
            with os.fdopen(descriptor, "w") as output:
                output.write(secrets.token_hex(32) + "\n")
                output.flush()
                os.fsync(output.fileno())
    private_regular(path)
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "r") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o077 or metadata.st_size > 256 or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
            raise ValueError("Local setup capability must be a bounded private regular file.")
        token = source.read(257).strip()
    if not 32 <= len(token) <= 128 or not all(value.isascii() and (value.isalnum() or value in "-_") for value in token):
        raise ValueError("Local setup capability must contain a valid random token.")
    return path


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("Usage: prepare-local-auth.py /private/path/backend.env")
    try:
        path = prepare(sys.argv[1], dict(os.environ))
    except (ValueError, OSError) as error:
        raise SystemExit(str(error)) from error
    if path is not None:
        print(path)


if __name__ == "__main__":
    main()
