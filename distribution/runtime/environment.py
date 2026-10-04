#!/usr/bin/env python3
"""Exec one child with its own environment; never evaluate environment files."""
import os
from pathlib import Path
import re
import shlex
import sys


def read_environment(path, raw=False):
    values = {}
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not raw:
            line = line.strip()
        key, separator, value = line.partition("=")
        if not separator or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key):
            raise ValueError("Invalid environment record")
        if not raw and value[:1] in ("'", '"'):
            parts = shlex.split(value, comments=True, posix=True)
            if len(parts) != 1:
                raise ValueError("Invalid quoted environment value")
            value = parts[0]
        values[key] = value
    return values


def main():
    boundary = sys.argv.index("--")
    values = {key: os.environ[key] for key in ("PATH", "HOME", "SSL_CERT_FILE") if key in os.environ}
    for argument in sys.argv[1:boundary]:
        mode, path = argument.split(":", 1)
        if mode == "set":
            key, value = path.split("=", 1)
            values[key] = value
        elif mode in ("raw", "shell"):
            values.update(read_environment(path, raw=mode == "raw"))
        else:
            raise ValueError("Invalid environment source")
    arguments = sys.argv[boundary + 1:]
    os.execvpe(arguments[0], arguments, values)


if __name__ == "__main__":
    main()
