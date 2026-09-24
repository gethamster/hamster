#!/usr/bin/env python3
"""Validate and install the digest-pinned GCP control plane.

Configuration contains references to existing Secrets, never their values.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
COMPONENTS = ("adam", "adam-runs", "horde", "releases", "signals")
MOUNTS = {"adam": "/data", "adam-runs": "/data", "horde": "/data", "releases": "/var/lib/releases", "signals": "/data"}
IMAGE = re.compile(r"[a-z0-9][a-z0-9./_:-]*@sha256:[a-f0-9]{64}\Z")
REVISION = re.compile(r"[a-f0-9]{40}\Z")
DNS = re.compile(r"[a-z][a-z0-9-]{0,61}[a-z0-9]\Z")
ENV_KEY = re.compile(r"[A-Z_][A-Z0-9_]*\Z")


class InvalidConfiguration(ValueError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise InvalidConfiguration(message)


def run(*command: str, output: bool = False) -> str:
    result = subprocess.run(command, check=True, text=True,
                            stdout=subprocess.PIPE if output else None)
    return result.stdout.strip() if output else ""


def read_json(path: Path) -> dict:
    value = json.loads(path.read_text())
    require(isinstance(value, dict), f"{path} must contain a JSON object")
    return value


def validate(stack: dict, images: dict) -> dict:
    require(stack.get("schema_version") == 1, "unsupported stack schema")
    require(images.get("schema_version") == 1, "unsupported image lock schema")
    cluster = stack.get("cluster", {})
    for key in ("gcp_project", "name", "zone", "namespace", "ax_namespace"):
        require(bool(DNS.fullmatch(cluster.get(key, ""))), f"cluster.{key} must be a DNS name")
    expected_context = f'gke_{cluster["gcp_project"]}_{cluster["zone"]}_{cluster["name"]}'
    require(cluster.get("kube_context") == expected_context,
            f"kube_context must equal {expected_context}")

    public = stack.get("public_adam", {})
    require(public.get("enabled") is True, "public Adam must be explicitly enabled")
    require(public.get("full_conversation_host_ready") is True,
            "the full conversational Adam host is not packaged or attested yet")
    require(bool(re.fullmatch(r"[a-z0-9.-]+", public.get("host", ""))) and
            "." in public["host"], "public Adam needs a DNS hostname")
    require(bool(DNS.fullmatch(public.get("tls_secret", ""))), "public Adam needs a TLS Secret")
    require(public.get("oidc_issuer", "").startswith("https://"), "OIDC issuer must use HTTPS")
    require(bool(public.get("oidc_audience")), "OIDC audience is required")
    allowlist = public.get("allowed_emails", [])
    require(isinstance(allowlist, list) and bool(allowlist) and
            all(isinstance(email, str) and "@" in email for email in allowlist),
            "invite-only Adam needs at least one allowed email")

    dependencies = stack.get("dependencies", {})
    dependency_pins = images.get("dependencies", {})
    require(set(dependencies) == {"walgit", "clickhouse"},
            "private WALGIT and ClickStack/ClickHouse endpoints are required")
    require(set(dependency_pins) == set(dependencies),
            "WALGIT and ClickStack/ClickHouse image pins are required")
    for name, dependency in dependencies.items():
        require(bool(DNS.fullmatch(dependency.get("namespace", ""))) and
                bool(DNS.fullmatch(dependency.get("service", ""))),
                f"{name} needs a private Kubernetes Service identity")
        require(isinstance(dependency.get("port"), int) and
                1 <= dependency["port"] <= 65535, f"{name} port must be valid")
        pin = dependency_pins[name]
        require(bool(IMAGE.fullmatch(pin.get("image", ""))),
                f"{name} image must be an immutable OCI digest")
        require(bool(REVISION.fullmatch(pin.get("source_revision", ""))),
                f"{name} source revision must be a full Git SHA")

    configured = stack.get("components", {})
    locked = images.get("components", {})
    require(set(configured) == set(COMPONENTS), "stack must configure the four products and Adam Runs host")
    require(set(locked) == set(COMPONENTS), "image lock must pin the four products and Adam Runs host")
    values = {"global": {"namespace": cluster["namespace"],
                         "axNamespace": cluster["ax_namespace"],
                         "publicAdam": {"enabled": True, "host": public["host"],
                                        "tlsSecret": public["tls_secret"],
                                        "oidcIssuer": public["oidc_issuer"],
                                        "oidcAudience": public["oidc_audience"],
                                        "allowedEmails": allowlist}},
              "components": {}}
    for name in COMPONENTS:
        config, pin = configured[name], locked[name]
        require(bool(IMAGE.fullmatch(pin.get("image", ""))),
                f"{name} image must be an immutable OCI digest")
        require(bool(REVISION.fullmatch(pin.get("source_revision", ""))),
                f"{name} source revision must be a full Git SHA")
        require(isinstance(config.get("port"), int) and 1 <= config["port"] <= 65535,
                f"{name} port must be valid")
        path = config.get("health_path", "")
        require(path == "" or (isinstance(path, str) and path.startswith("/")),
                f"{name} health path must start with /")
        require(isinstance(config.get("storage_gib"), int) and config["storage_gib"] >= 1,
                f"{name} storage_gib must be positive")
        secret = config.get("existing_secret", "")
        require(bool(DNS.fullmatch(secret)), f"{name} needs an existing environment Secret")
        keys = config.get("required_secret_keys", [])
        require(isinstance(keys, list) and all(isinstance(k, str) and ENV_KEY.fullmatch(k)
                                               for k in keys), f"{name} secret keys are invalid")
        config_secret = config.get("config_secret", "")
        config_mount = config.get("config_mount", "")
        require((not config_secret and not config_mount) or
                (bool(DNS.fullmatch(config_secret)) and isinstance(config_mount, str)
                 and config_mount.startswith("/") and config_mount != MOUNTS[name]),
                f"{name} config Secret and distinct absolute mount are required together")
        values["components"][name] = {
            "image": pin["image"], "port": config["port"], "healthPath": path,
            "storageGi": config["storage_gib"], "existingSecret": secret,
            "configSecret": config_secret, "configMount": config_mount,
            "dataMount": MOUNTS[name],
        }

    ax = images.get("ax", {})
    require(ax.get("revision") == "d8ed0fe38bceb7842d3c47817d53d16ccdfcb601",
            "unsupported AX revision")
    require(ax.get("substrate_revision") == "672533541dbfcd29084e4de2475267088bda3651",
            "unsupported Substrate revision")
    for key in ("runner_image", "controller_image", "server_image", "worker_image"):
        require(bool(IMAGE.fullmatch(ax.get(key, ""))), f"AX {key} needs a pinned digest")
    bridge = images.get("bridge", {})
    require(bool(IMAGE.fullmatch(bridge.get("image", ""))),
            "Horde bridge image must be an immutable OCI digest")
    require(bool(REVISION.fullmatch(bridge.get("source_revision", ""))),
            "Horde bridge source revision must be a full Git SHA")
    require(bridge.get("horde_image") == locked["horde"]["image"],
            "Horde bridge must contain the matching locked Horde CLI image")
    bridge_config = stack.get("bridge", {})
    require(isinstance(bridge_config.get("port"), int) and
            1 <= bridge_config["port"] <= 65535, "Horde bridge port must be valid")
    require(bool(DNS.fullmatch(bridge_config.get("config_secret", ""))),
            "Horde bridge needs a config Secret with hashed per-project tokens")
    values["bridge"] = {"image": bridge["image"], "port": bridge_config["port"],
                        "configSecret": bridge_config["config_secret"]}
    return values


def check_cluster(stack: dict) -> None:
    cluster = stack["cluster"]
    current = run("kubectl", "config", "current-context", output=True)
    require(current == cluster["kube_context"], "active kubectl context differs from selected GKE cluster")
    info = json.loads(run("gcloud", "container", "clusters", "describe", cluster["name"],
                          f'--zone={cluster["zone"]}', f'--project={cluster["gcp_project"]}',
                          "--format=json", output=True))
    require(info.get("privateClusterConfig", {}).get("enablePrivateNodes") is True,
            "cluster must use private nodes")
    dataplane = info.get("networkConfig", {}).get("datapathProvider") == "ADVANCED_DATAPATH"
    calico = (info.get("networkPolicy", {}).get("enabled") is True and
              info.get("addonsConfig", {}).get("networkPolicyConfig", {}).get("disabled") is not True)
    require(dataplane or calico, "cluster must enforce NetworkPolicy")


def check_secrets(stack: dict) -> None:
    namespace = stack["cluster"]["namespace"]
    context = stack["cluster"]["kube_context"]
    for name, config in stack["components"].items():
        secret_name = config["existing_secret"]
        secret = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "secret", secret_name, "-o", "json", output=True))
        keys = set(secret.get("data", {}))
        missing = set(config.get("required_secret_keys", [])) - keys
        require(not missing, f"{name} Secret is missing keys: {', '.join(sorted(missing))}")
        if name == "releases":
            require(config.get("config_secret"), "Releases needs its project config Secret")
        if config.get("config_secret"):
            run("kubectl", "--context", context, "-n", namespace,
                "get", "secret", config["config_secret"], "-o", "name", output=True)
    run("kubectl", "--context", context, "-n", namespace,
        "get", "secret", stack["public_adam"]["tls_secret"], "-o", "name", output=True)
    bridge = json.loads(run("kubectl", "--context", context, "-n", namespace,
                            "get", "secret", stack["bridge"]["config_secret"],
                            "-o", "json", output=True))
    require("config.json" in bridge.get("data", {}),
            "Horde bridge Secret must contain config.json")


def check_ax(stack: dict) -> None:
    context = stack["cluster"]["kube_context"]
    namespace = stack["cluster"]["ax_namespace"]
    controller = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "deployment", "ax-controller", "-o", "json", output=True))
    require(controller.get("status", {}).get("availableReplicas", 0) >= 1,
            "AX controller has no available replica")
    for service_namespace, service_name in ((namespace, "ax-server"),
                                            ("ate-system", "atenet-router")):
        service = json.loads(run("kubectl", "--context", context, "-n", service_namespace,
                                 "get", "service", service_name, "-o", "json", output=True))
        require(service.get("spec", {}).get("type") == "ClusterIP",
                f"{service_name} must remain a private ClusterIP Service")


def check_dependencies(stack: dict, images: dict) -> None:
    context = stack["cluster"]["kube_context"]
    for name, dependency in stack["dependencies"].items():
        namespace, service_name = dependency["namespace"], dependency["service"]
        service = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                 "get", "service", service_name, "-o", "json", output=True))
        require(service.get("spec", {}).get("type") == "ClusterIP",
                f"{name} must be a private ClusterIP Service")
        require(dependency["port"] in [port.get("port") for port in service["spec"].get("ports", [])],
                f"{name} Service does not expose the configured port")
        slices = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "endpointslices", "-l",
                                f"kubernetes.io/service-name={service_name}",
                                "-o", "json", output=True))
        ready = [endpoint for item in slices.get("items", [])
                 for endpoint in item.get("endpoints", [])
                 if endpoint.get("conditions", {}).get("ready") is True]
        require(bool(ready), f"{name} has no ready private endpoint")
        pinned_image = images["dependencies"][name]["image"]
        pod_names = {endpoint.get("targetRef", {}).get("name") for endpoint in ready
                     if endpoint.get("targetRef", {}).get("kind") == "Pod"}
        require(bool(pod_names) and None not in pod_names,
                f"{name} endpoints must identify running pods for pin verification")
        for pod_name in pod_names:
            pod = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                 "get", "pod", pod_name, "-o", "json", output=True))
            deployed = {container.get("image") for container in pod.get("spec", {}).get("containers", [])}
            require(pinned_image in deployed,
                    f"{name} pod {pod_name} does not use its locked image digest")


def status(stack: dict, images: dict) -> None:
    context = stack["cluster"]["kube_context"]
    namespace = stack["cluster"]["namespace"]
    for name in COMPONENTS:
        run("kubectl", "--context", context, "-n", namespace,
            "rollout", "status", f"statefulset/{name}", "--timeout=120s")
        service = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                 "get", "service", name, "-o", "json", output=True))
        require(service.get("spec", {}).get("type") == "ClusterIP",
                f"{name} must remain a private ClusterIP Service")
    bridge_service = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                    "get", "service", "horde-bridge", "-o", "json", output=True))
    require(bridge_service.get("spec", {}).get("type") == "ClusterIP",
            "Horde bridge must remain a private ClusterIP Service")
    check_ax(stack)
    check_dependencies(stack, images)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("render", "preflight", "install", "status"))
    parser.add_argument("--stack", required=True, type=Path)
    parser.add_argument("--images", required=True, type=Path)
    args = parser.parse_args()
    try:
        stack, images = read_json(args.stack), read_json(args.images)
        values = validate(stack, images)
        if args.action == "render":
            print(json.dumps(values, indent=2))
            return 0
        check_cluster(stack)
        if args.action == "status":
            status(stack, images)
            print("Control-plane workloads and private AX endpoints are ready")
            return 0
        check_secrets(stack)
        check_ax(stack)
        check_dependencies(stack, images)
        if args.action == "preflight":
            print("Preflight passed; no changes made")
            return 0
        with tempfile.TemporaryDirectory(prefix="hamster-system-") as directory:
            values_path = Path(directory) / "values.json"
            values_path.write_text(json.dumps(values))
            run("helm", "upgrade", "--install", "hamster-system", str(ROOT / "charts/system"),
                "--kube-context", stack["cluster"]["kube_context"],
                "--namespace", stack["cluster"]["namespace"],
                "--values", str(values_path), "--wait", "--timeout", "10m")
        status(stack, images)
        print("Control-plane workloads installed; complete the end-to-end canary before production")
        return 0
    except (InvalidConfiguration, OSError, json.JSONDecodeError, subprocess.CalledProcessError) as error:
        print(f"system: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
