#!/usr/bin/env python3
"""Add local sandbox access to a complete Mac or Linux native catalog.

Studio places sandboxes only through sandbox access, which fronts an OpenShell
gateway running sandboxes on the user's Docker. This adds the ``openshell``,
``local-sandbox-access`` and ``sandbox-images`` components, their two services, the
``system sandbox prepare`` and ``system sandbox enroll`` initialisers, and Studio's
sandbox access settings. Artifact entries are placeholders until
``native-local-darwin.py assemble`` binds the built archives.

``native-local-darwin-sandbox.py --catalog current.json --output candidate.json [--platform linux-x86_64]``

The Mac (darwin-arm64) is the default. On Linux the same overlay runs sandboxes on
Docker Engine; ``system sandbox prepare`` picks the host's Docker networking.
"""
import argparse
import copy
import json
from pathlib import Path

GATEWAY_PORT = 17422
ACCESS_PORT = 17423
OWNER_PORT = 17424
KNOWLEDGE_BUCKET = "knowledge"
# The bounded model policy the developer stack gives Studio (packages/system/src/dev/stack.rs).
LOCAL_MODEL_POLICY = json.dumps({
    "max_calls": 100, "max_input_bytes": 67_108_864, "max_output_bytes": 8_388_608,
    "max_output_tokens": 16_384, "duration_seconds": 3600,
    "aggregate": {"max_calls": 1000, "max_input_bytes": 536_870_912,
                  "max_output_bytes": 134_217_728, "window_seconds": 3600}}, separators=(",", ":"))
PLATFORMS = {"darwin-arm64": {"os": "darwin", "architecture": "arm64"},
             "linux-x86_64": {"os": "linux", "architecture": "x86_64"}}
# Docker's CLI lives in /usr/bin with Docker Engine, and under /usr/local/bin or
# /opt/homebrew/bin with Docker Desktop and OrbStack.
HELPER_PATH = "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"


def placeholder(platform):
    return {"archive": "pending.tar.gz", "sha256": "0" * 64, "bytes": 1,
            "sourceCommit": "0" * 40, "platform": dict(PLATFORMS[platform])}


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def compose(catalog, platform="darwin-arm64", chief=True):
    require(platform in PLATFORMS, f"unsupported platform {platform}")
    result = copy.deepcopy(catalog)
    profile = result["profile"]
    services = profile["services"]
    require("studio" in services and "identity" in services and "system-helper" in profile["artifacts"],
            "a complete native catalog with Studio, identity and the system helper is required")
    require(profile["artifacts"]["system-helper"].get("platform", PLATFORMS[platform]) == PLATFORMS[platform],
            f"the catalog does not target {platform}")
    sandbox = "{state}/config/sandbox"
    # The sandbox services arrive once; a catalog that has them keeps them as they are.
    if not {"openshell-gateway", "sandbox-access"} <= set(services):
        add_sandbox_services(result, platform)
    # Native profiles reject Docker environment overrides. Repair the brief
    # inherited override while keeping the user's other explicit choices.
    gateway = services["openshell-gateway"]
    services["openshell-gateway"] = {**gateway, "inheritEnvironment": [
        name for name in gateway.get("inheritEnvironment", []) if name != "DOCKER_HOST"]}
    # Chief's own pieces are added to catalogs that already had sandbox access too.
    # A Mac release adds them only with its sandbox agent (``chief``), so publishing a
    # single other Mac component keeps working before one exists.
    if chief:
        add_owner(result, sandbox, platform)
        add_knowledge_store(result)
        result["profile"]["services"]["studio"]["environment"].setdefault(
            "STUDIO_PROVIDER_INTERACTIVE_POLICY_JSON", LOCAL_MODEL_POLICY)
    refresh_initializers(result)
    return result


def refresh_initializers(result):
    """Refresh owned sandbox hooks in retained catalogs as well as new ones."""
    profile = result["profile"]
    services = profile["services"]
    if not {"openshell-gateway", "sandbox-access", "studio"} <= set(services):
        return
    if "system-helper" not in profile["artifacts"]:
        return
    ports = ["--gateway-port", "{port:openshell-gateway/http}", "--access-port", "{port:sandbox-access/http}",
             "--studio-port", "{port:studio/http}", "--state", "{state}"]
    helper = {"artifact": "system-helper", "executable": "bin/system",
              # Docker's CLI and its socket live under the user's home on Docker Desktop and OrbStack.
              "environment": {"PATH": HELPER_PATH}}
    owned = {"openshell-gateway": "prepare", "studio": "enroll", "sandbox-owner": "migrate-keys"}
    initialise = [item for item in result.get("initialise", [])
                  if not (item.get("artifact") == "system-helper"
                          and item.get("arguments", [])[:2] == ["sandbox", owned.get(item.get("service"))])]
    initialise.append({**helper, "service": "openshell-gateway",
                       "arguments": ["sandbox", "prepare", *ports, "--openshell", "{artifact:openshell}",
                                     "--images", "{artifact:sandbox-images}",
                                     "--access", "{artifact:local-sandbox-access}"],
                       # Every start: it is idempotent, and it loads and tags owner images a
                       # dangling-image prune removed while the installation was stopped.
                       "unlessExists": "config/sandbox/refresh-on-start"})
    initialise.append({**helper, "service": "studio",
                       "arguments": ["sandbox", "enroll", *ports],
                       "unlessExists": "config/sandbox/enrolled.json"})
    if "sandbox-owner" in services:
        initialise.append({**helper, "service": "sandbox-owner",
                       "arguments": ["sandbox", "migrate-keys", *ports,
                                     "--openshell", "{artifact:openshell}"],
                       "unlessExists": "config/sandbox/p384-key-migration-complete"})
    result["initialise"] = initialise


def add_sandbox_services(result, platform):
    """OpenShell, local sandbox access, their images and the prepare and enroll steps."""
    profile = result["profile"]
    services = profile["services"]
    used = {port for service in services.values() for port in service.get("ports", {}).values()}
    require(GATEWAY_PORT not in used and ACCESS_PORT not in used, "sandbox ports are already assigned")
    # A local build enrolls with a local provisioner credential; the standalone
    # ``sandbox-access`` component keeps its own source and pin.
    for name in ("openshell", "local-sandbox-access", "sandbox-images"):
        profile["artifacts"].setdefault(name, placeholder(platform))
    sandbox = "{state}/config/sandbox"
    # OpenShell's gateway binds its Docker driver socket under XDG_STATE_HOME
    # (openshell/run/docker/<id>/driver.sock), and a Unix socket path must fit in
    # 108 bytes. Linux homes put the state deep under ~/.local/share, so Linux
    # gets a short folder; the Mac keeps the folder its installations already use.
    gateway_state = "sbx" if platform.startswith("linux") else "config/sandbox/gateway-state"
    services["openshell-gateway"] = {
        "artifact": "openshell", "role": "service", "executable": "bin/openshell-gateway",
        "arguments": ["--config", sandbox + "/gateway.toml"],
        "environment": {"XDG_CONFIG_HOME": sandbox + "/xdg-config", "XDG_STATE_HOME": "{state}/" + gateway_state,
                        "OPENSHELL_WORKSPACE": "system-local",
                        # Hamster OSS turns OpenShell's upstream telemetry off.
                        "OPENSHELL_TELEMETRY_ENABLED": "false", "RUST_LOG": "info,openshell_server::multiplex=warn"},
        "inheritEnvironment": ["HOME"], "ports": {"http": GATEWAY_PORT}, "stateDirectories": [gateway_state],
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
    result["readiness"]["openshell-gateway"] = {"tcpPort": "http"}
    result["readiness"]["sandbox-access"] = {"http": "http://127.0.0.1:{port:sandbox-access/http}/ready"}
    order = [name for name in result["order"] if name not in ("openshell-gateway", "sandbox-access")]
    position = order.index("studio")
    result["order"] = order[:position] + ["openshell-gateway", "sandbox-access"] + order[position:]


def add_owner(result, sandbox, platform):
    """The sandbox owner: the only component that starts Chief's workspace and threads.

    Studio queues a placement; the owner (``system-agent minion-owner``, from the agent
    artifact) starts it through sandbox access, as on Standalone. Its execution grant is
    Studio's own organization grant. The images carry no agent: the owner delivers one.
    A Linux agent package carries that in-sandbox agent itself (``sandbox/agent.json``,
    built from its own executable); a Mac package cannot, so the Mac catalog gains a
    ``sandbox-agent`` component holding the Linux arm64 bundle.
    """
    services = result["profile"]["services"]
    agent = services["agent"]
    executable = agent.get("runtimeExecutable")
    require(executable and executable.endswith("/bin/system-agent"), "the agent service names no system-agent runtime")
    if "sandbox-owner" in services:
        return
    used = {port for service in services.values() for port in service.get("ports", {}).values()}
    require(OWNER_PORT not in used, "the sandbox owner port is already assigned")
    state = "data/sandbox-owner"
    delivered = []
    if platform.startswith("darwin"):
        result["profile"]["artifacts"].setdefault("sandbox-agent", placeholder(platform))
        delivered = ["--sandbox-agent", "{artifact:sandbox-agent}"]
    services["sandbox-owner"] = {
        "artifact": agent["artifact"], "role": "service", "executable": executable,
        "arguments": ["minion-owner", "--runtime", "{state}/" + state,
                      "--sandbox-access", "http://127.0.0.1:{port:sandbox-access/http}", "--workspace", "local",
                      "--policy", sandbox + "/policies/thread-minion.yaml",
                      "--workspace-policy", sandbox + "/policies/team-workspace.yaml",
                      "--retain-replaced-workspaces", "true", "--step-up-runtimes", "docker",
                      "--system-url", "http://127.0.0.1:{port:studio/http}",
                      "--ingress-listen", "127.0.0.1:{port:http}", "--ingress-url", "http://127.0.0.1:{port:http}/",
                      *delivered],
        "environment": {"SYSTEM_SERVICE_IDENTITY_FILE": "{state}/config/studio-identity/sandbox-owner-identity.json",
                        **({"LD_LIBRARY_PATH": agent["environment"]["LD_LIBRARY_PATH"]}
                           if "LD_LIBRARY_PATH" in agent.get("environment", {}) else {})},
        "inheritEnvironment": [], "ports": {"http": OWNER_PORT}, "stateDirectories": [state],
    }
    files = [item for item in result.get("files", []) if item.get("path") != state + "/execution.json"]
    files.append({"path": state + "/execution.json", "overwrite": True,
                  "content": "{config:studio.STUDIO_ORGANIZATION_EXECUTION_JSON}"})
    result["files"] = files
    result["readiness"]["sandbox-owner"] = {"tcpPort": "http"}
    order = [name for name in result["order"] if name != "sandbox-owner"]
    order.insert(order.index("studio") + 1, "sandbox-owner")
    result["order"] = order


def add_knowledge_store(result):
    """Studio keeps knowledge files in the installation's RustFS, in a versioned bucket.

    Chief's knowledge, memory and vocabulary calls fail without it. Publication reads
    exact object versions, so the bucket is created with versioning on each start
    (both steps are idempotent), using the bundled MinIO client as the Our Git bucket does.
    """
    services = result["profile"]["services"]
    rustfs = services["rustfs"]["environment"]
    # Run the MinIO client the installation already uses for its Our Git bucket: the
    # minio-client artifact on Linux, the walgit artifact's own copy on the Mac.
    bucket_step = next((item for item in result.get("initialise", []) if item.get("executable") == "bin/mc"), None)
    require(bucket_step is not None, "the knowledge bucket needs the catalog's MinIO client step")
    mc_artifact = bucket_step.get("artifact") or services[bucket_step["service"]]["artifact"]
    services["studio"]["environment"].update({
        "SYSTEM_KNOWLEDGE_S3_ENDPOINT": "http://127.0.0.1:{port:rustfs/http}",
        "SYSTEM_KNOWLEDGE_S3_BUCKET": KNOWLEDGE_BUCKET,
        "SYSTEM_KNOWLEDGE_S3_ACCESS_KEY": rustfs["RUSTFS_ACCESS_KEY"],
        "SYSTEM_KNOWLEDGE_S3_SECRET_KEY": rustfs["RUSTFS_SECRET_KEY"],
    })
    client = {"artifact": mc_artifact, "executable": "bin/mc", "service": "studio",
              "environment": {"MC_HOST_LOCAL": "http://" + rustfs["RUSTFS_ACCESS_KEY"] + ":" + rustfs["RUSTFS_SECRET_KEY"]
                              + "@127.0.0.1:{port:rustfs/http}"},
              # No step writes this marker, so both run on every start.
              "unlessExists": "data/knowledge-bucket-checked"}
    steps = [item for item in result["initialise"]
             if not (item.get("executable") == "bin/mc" and "LOCAL/" + KNOWLEDGE_BUCKET in item.get("arguments", []))]
    steps.append({**client, "arguments": ["--config-dir", "{state}/config/mc", "mb", "--ignore-existing", "LOCAL/" + KNOWLEDGE_BUCKET]})
    steps.append({**client, "arguments": ["--config-dir", "{state}/config/mc", "version", "enable", "LOCAL/" + KNOWLEDGE_BUCKET]})
    result["initialise"] = steps


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--platform", default="darwin-arm64", choices=sorted(PLATFORMS))
    args = parser.parse_args()
    require(not args.output.exists(), "output must be a new file")
    catalog = json.loads(args.catalog.read_bytes())
    args.output.write_text(json.dumps(compose(catalog, args.platform), indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
