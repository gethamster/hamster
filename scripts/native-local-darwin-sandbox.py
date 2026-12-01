#!/usr/bin/env python3
"""Add local sandbox access to a complete Mac native catalog.

Studio places sandboxes only through sandbox access, which fronts an OpenShell
gateway running sandboxes on the user's Docker. This adds the ``openshell``,
``local-sandbox-access`` and ``sandbox-images`` components, their two services, the
``system sandbox prepare`` and ``system sandbox enroll`` initialisers, and Studio's
sandbox access settings. Artifact entries are placeholders until
``native-local-darwin.py assemble`` binds the built archives.

``native-local-darwin-sandbox.py --catalog current.json --output candidate.json``
"""
import argparse
import copy
import json
from pathlib import Path

GATEWAY_PORT = 17422
ACCESS_PORT = 17423
PLATFORM = {"os": "darwin", "architecture": "arm64"}
PLACEHOLDER = {"archive": "pending.tar.gz", "sha256": "0" * 64, "bytes": 1,
               "sourceCommit": "0" * 40, "platform": PLATFORM}


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def compose(catalog):
    result = copy.deepcopy(catalog)
    profile = result["profile"]
    services = profile["services"]
    require("studio" in services and "identity" in services and "system-helper" in profile["artifacts"],
            "a complete Mac catalog with Studio, identity and the system helper is required")
    used = {port for service in services.values() for port in service.get("ports", {}).values()}
    require(GATEWAY_PORT not in used and ACCESS_PORT not in used, "sandbox ports are already assigned")
    # The Mac build enrolls with a local provisioner credential; the standalone
    # ``sandbox-access`` component keeps its own source and pin.
    for name in ("openshell", "local-sandbox-access", "sandbox-images"):
        profile["artifacts"].setdefault(name, dict(PLACEHOLDER))
    sandbox = "{state}/config/sandbox"
    services["openshell-gateway"] = {
        "artifact": "openshell", "role": "service", "executable": "bin/openshell-gateway",
        "arguments": ["--config", sandbox + "/gateway.toml"],
        "environment": {"XDG_CONFIG_HOME": sandbox + "/xdg-config", "XDG_STATE_HOME": sandbox + "/gateway-state",
                        "OPENSHELL_WORKSPACE": "system-local",
                        # Hamster OSS turns OpenShell's upstream telemetry off.
                        "OPENSHELL_TELEMETRY_ENABLED": "false", "RUST_LOG": "info,openshell_server::multiplex=warn"},
        "inheritEnvironment": ["HOME"], "ports": {"http": GATEWAY_PORT}, "stateDirectories": ["config/sandbox/gateway-state"],
    }
    services["sandbox-access"] = {
        "artifact": "local-sandbox-access", "role": "service", "executable": "bin/system-sandbox-access",
        "arguments": [], "environment": {"SANDBOX_ACCESS_CONFIG": sandbox + "/access.json"},
        "inheritEnvironment": [], "ports": {"http": ACCESS_PORT}, "stateDirectories": ["config/sandbox/access-state"],
    }
    # OpenShell accepts a plain-HTTP OIDC issuer only on a numeric loopback address.
    identity = services["identity"]["arguments"]
    position = identity.index("--issuer")
    identity[position + 1] = identity[position + 1].replace("http://localhost:", "http://127.0.0.1:")
    studio = services["studio"]["environment"]
    studio["STUDIO_SANDBOX_ACCESS_URL"] = "http://127.0.0.1:{port:sandbox-access/http}"
    studio["STUDIO_SANDBOX_ACCESS_TENANT"] = "local"
    ports = ["--gateway-port", "{port:openshell-gateway/http}", "--access-port", "{port:sandbox-access/http}",
             "--studio-port", "{port:studio/http}", "--state", "{state}"]
    helper = {"artifact": "system-helper", "executable": "bin/system",
              # Docker's CLI and its socket live under the user's home on Docker Desktop and OrbStack.
              "environment": {"PATH": "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"}}
    initialise = [item for item in result.get("initialise", [])
                  if not (item.get("artifact") == "system-helper" and item.get("arguments", [""])[0] == "sandbox")]
    initialise.append({**helper, "service": "openshell-gateway",
                       "arguments": ["sandbox", "prepare", *ports, "--openshell", "{artifact:openshell}",
                                     "--images", "{artifact:sandbox-images}"],
                       "unlessExists": "config/sandbox/prepared.json"})
    initialise.append({**helper, "service": "studio",
                       "arguments": ["sandbox", "enroll", *ports],
                       "unlessExists": "config/sandbox/enrolled.json"})
    result["initialise"] = initialise
    result["readiness"]["openshell-gateway"] = {"tcpPort": "http"}
    result["readiness"]["sandbox-access"] = {"http": "http://127.0.0.1:{port:sandbox-access/http}/ready"}
    order = [name for name in result["order"] if name not in ("openshell-gateway", "sandbox-access")]
    position = order.index("studio")
    result["order"] = order[:position] + ["openshell-gateway", "sandbox-access"] + order[position:]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    require(not args.output.exists(), "output must be a new file")
    catalog = json.loads(args.catalog.read_bytes())
    args.output.write_text(json.dumps(compose(catalog), indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
