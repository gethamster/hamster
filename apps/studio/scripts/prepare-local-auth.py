#!/usr/bin/env python3
"""Prepare the local enrollment capability without displaying its value."""
from __future__ import annotations

import ipaddress
import os
from pathlib import Path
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
    config = Path(config_path)
    private_regular(config)
    required = ("ZITADEL_API_URL", "OIDC_ISSUER", "OIDC_CLIENT_ID", "ZITADEL_ORG_ID", "IDENTITY_MODE")
    for suffix in required:
        if not setting(environment, suffix):
            raise ValueError(f"Dedicated Zitadel is required: configure STUDIO_{suffix}; see deploy/identity/README.md.")
    from urllib.parse import urlsplit
    for suffix in ("ZITADEL_API_URL", "OIDC_ISSUER"):
        text = setting(environment, suffix)
        origin = urlsplit(text)
        local = origin.hostname == "localhost"
        try:
            local = local or ipaddress.ip_address(origin.hostname).is_loopback
        except ValueError:
            pass
        if origin.scheme not in ("http", "https") or not origin.hostname or (origin.scheme == "http" and not local) or origin.port == {"http":80,"https":443}.get(origin.scheme) or any((origin.username, origin.password, origin.path, origin.query, origin.fragment)):
            raise ValueError("Identity URLs require canonical HTTPS origins, or HTTP loopback.")
    key = setting(environment, "ZITADEL_SERVICE_KEY_FILE")
    token = setting(environment, "ZITADEL_SERVICE_TOKEN_FILE")
    if bool(key) == bool(token):
        raise ValueError("Configure exactly one private Zitadel service key or token file.")
    for value in (key, token, setting(environment, "IDENTITY_SETUP_TOKEN_FILE")):
        if value:
            path = Path(value)
            if not path.is_absolute():
                raise ValueError("Identity credential paths must be absolute.")
            private_regular(path)
    if setting(environment, "IDENTITY_MODE") not in ("local", "hosted"):
        raise ValueError("STUDIO_IDENTITY_MODE must be local or hosted.")
    return None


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
