#!/usr/bin/env python3
"""Validate and install the digest-pinned GCP control plane.

Configuration contains references to existing Secrets, never their values.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
COMPONENTS = ("adam", "adam-runs", "horde", "releases", "signals")
MOUNTS = {"adam": "/data", "adam-runs": "/data", "horde": "/data", "releases": "/var/lib/releases", "signals": "/data"}
IMAGE = re.compile(r"[a-z0-9][a-z0-9./_:-]*@sha256:[a-f0-9]{64}\Z")
REVISION = re.compile(r"[a-f0-9]{40}\Z")
DNS = re.compile(r"[a-z][a-z0-9-]{0,61}[a-z0-9]\Z")
ENV_KEY = re.compile(r"[A-Z_][A-Z0-9_]*\Z")
REQUIRED_SECRET_KEYS = {
    "adam": set(),
    "adam-runs": {
        "ADAM_RUNS_DATABASE", "ADAM_RUNS_OIDC_ISSUER", "ADAM_RUNS_OIDC_AUDIENCE",
        "ADAM_RUNS_OIDC_JWKS_URL", "ADAM_RUNS_GRANTS_JSON",
        "ADAM_RUNS_HORDE_BRIDGE_URL", "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
        "ADAM_RUNS_ACCEPTANCE_HMAC_KEY", "ADAM_RELEASES_API_TOKEN",
    },
    "horde": {"HORDE_RUN_ATTESTATION_KEY"},
    "releases": {"RELEASES_API_TOKEN", "RELEASES_HORDE_ATTESTATION_KEY",
                 "RELEASES_ADAM_ACCEPTANCE_KEY", "RELEASES_CONFIG", "RELEASES_DB",
                 "RELEASES_BIND"},
    "signals": {"TENANT_TOKENS_JSON", "DATABASE_PATH"},
}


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
    for key in ("gcp_project", "name", "zone", "namespace", "system_node_pool", "ax_namespace",
                "ate_namespace", "ax_worker_pool"):
        require(bool(DNS.fullmatch(cluster.get(key, ""))), f"cluster.{key} must be a DNS name")
    expected_context = f'gke_{cluster["gcp_project"]}_{cluster["zone"]}_{cluster["name"]}'
    require(cluster.get("kube_context") == expected_context,
            f"kube_context must equal {expected_context}")
    pull_secret = cluster.get("image_pull_secret", "")
    require(not pull_secret or bool(DNS.fullmatch(pull_secret)),
            "image_pull_secret must name an existing Kubernetes Secret")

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
        mode = dependency.get("mode", "")
        require(mode == "external" or (name == "walgit" and mode == "bundled"),
                f"{name} has unsupported installation mode")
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
    walgit = dependencies["walgit"]
    if walgit["mode"] == "bundled":
        require(walgit["namespace"] == cluster["namespace"] and walgit["service"] == "walgit"
                and walgit["port"] == 8080,
                "bundled WALGIT must use its private Service in the system namespace")
        require(bool(DNS.fullmatch(walgit.get("bucket", ""))),
                "bundled WALGIT needs a GCS bucket")
        require(bool(re.fullmatch(r"[a-z][a-z0-9-]*@[a-z][a-z0-9-]*\.iam\.gserviceaccount\.com",
                                  walgit.get("gcp_service_account", ""))),
                "bundled WALGIT needs a GCP Workload Identity service account")
        for key in ("config_secret", "env_secret"):
            require(bool(DNS.fullmatch(walgit.get(key, ""))),
                    f"bundled WALGIT needs an existing {key}")
        require(isinstance(walgit.get("cache_gib"), int) and walgit["cache_gib"] >= 20,
                "bundled WALGIT cache PVC must be at least 20 GiB")

    configured = stack.get("components", {})
    locked = images.get("components", {})
    require(set(configured) == set(COMPONENTS), "stack must configure the four products and Adam Runs host")
    require(set(locked) == set(COMPONENTS), "image lock must pin the four products and Adam Runs host")
    values = {"global": {"namespace": cluster["namespace"],
                         "imagePullSecret": pull_secret,
                         "systemNodePool": cluster["system_node_pool"],
                         "axNamespace": cluster["ax_namespace"],
                         "ateNamespace": cluster["ate_namespace"],
                         "axWorkerPool": cluster["ax_worker_pool"],
                         "publicAdam": {"enabled": True, "host": public["host"],
                                        "tlsSecret": public["tls_secret"],
                                        "oidcIssuer": public["oidc_issuer"],
                                        "oidcAudience": public["oidc_audience"],
                                        "allowedEmails": allowlist}},
              "components": {},
              "dependencies": {"walgit": {
                  "mode": walgit["mode"],
                  **({"image": dependency_pins["walgit"]["image"],
                      "port": walgit["port"], "configSecret": walgit["config_secret"],
                      "envSecret": walgit["env_secret"], "cacheGi": walgit["cache_gib"],
                      "gcpServiceAccount": walgit["gcp_service_account"]}
                     if walgit["mode"] == "bundled" else {}),
              }}}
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
        require(REQUIRED_SECRET_KEYS[name] <= set(keys),
                f"{name} required_secret_keys must include the service contract keys")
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
    require(cluster["system_node_pool"] != "ax-workers",
            "control-plane services cannot share the AX worker node pool")
    run("gcloud", "container", "node-pools", "describe", cluster["system_node_pool"],
        f'--cluster={cluster["name"]}', f'--zone={cluster["zone"]}',
        f'--project={cluster["gcp_project"]}', "--format=value(name)", output=True)
    walgit = stack["dependencies"]["walgit"]
    if walgit["mode"] == "bundled":
        run("gcloud", "storage", "buckets", "describe", f'gs://{walgit["bucket"]}',
            f'--project={cluster["gcp_project"]}', "--format=value(name)", output=True)
        run("gcloud", "iam", "service-accounts", "describe", walgit["gcp_service_account"],
            f'--project={cluster["gcp_project"]}', "--format=value(email)", output=True)
        bucket_policy = json.loads(run("gcloud", "storage", "buckets", "get-iam-policy",
                                       f'gs://{walgit["bucket"]}',
                                       f'--project={cluster["gcp_project"]}',
                                       "--format=json", output=True))
        member = f'serviceAccount:{walgit["gcp_service_account"]}'
        roles = {binding["role"] for binding in bucket_policy.get("bindings", [])
                 if member in binding.get("members", [])}
        require({"roles/storage.objectAdmin", "roles/storage.bucketViewer"} <= roles,
                "WALGIT service account needs bucket-scoped object and bucket access")
        sa_policy = json.loads(run("gcloud", "iam", "service-accounts", "get-iam-policy",
                                   walgit["gcp_service_account"],
                                   f'--project={cluster["gcp_project"]}',
                                   "--format=json", output=True))
        workload_member = (f'serviceAccount:{cluster["gcp_project"]}.svc.id.goog'
                           f'[{cluster["namespace"]}/walgit]')
        require(any(binding.get("role") == "roles/iam.workloadIdentityUser" and
                    workload_member in binding.get("members", [])
                    for binding in sa_policy.get("bindings", [])),
                "WALGIT Kubernetes ServiceAccount lacks Workload Identity binding")


def check_secrets(stack: dict) -> None:
    namespace = stack["cluster"]["namespace"]
    context = stack["cluster"]["kube_context"]
    pull_secret = stack["cluster"].get("image_pull_secret", "")
    if pull_secret:
        secret = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "secret", pull_secret, "-o", "json", output=True))
        require(secret.get("type") == "kubernetes.io/dockerconfigjson",
                "image_pull_secret must be a Docker registry pull Secret")
    envs = {}
    for name, config in stack["components"].items():
        secret_name = config["existing_secret"]
        secret = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "secret", secret_name, "-o", "json", output=True))
        keys = set(secret.get("data", {}))
        missing = set(config.get("required_secret_keys", [])) - keys
        require(not missing, f"{name} Secret is missing keys: {', '.join(sorted(missing))}")
        envs[name] = {key: base64.b64decode(value).decode("utf-8")
                      for key, value in secret.get("data", {}).items()
                      if key in REQUIRED_SECRET_KEYS[name]}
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
    check_secret_contract(stack, envs, bridge)
    walgit = stack["dependencies"]["walgit"]
    if walgit["mode"] == "bundled":
        config_secret = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                       "get", "secret", walgit["config_secret"],
                                       "-o", "json", output=True))
        require("walgit.toml" in config_secret.get("data", {}),
                "WALGIT config Secret must contain walgit.toml")
        config_text = base64.b64decode(config_secret["data"]["walgit.toml"]).decode("utf-8")
        check_walgit_config(config_text, walgit)
        env_secret = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                    "get", "secret", walgit["env_secret"],
                                    "-o", "json", output=True))
        secret_value = env_secret.get("data", {}).get("WALGIT__SERVER__AUTH__SESSION_SECRET", "")
        require(len(base64.b64decode(secret_value)) >= 32,
                "WALGIT OIDC session secret needs at least 32 bytes")


def check_walgit_config(text: str, dependency: dict) -> None:
    config = tomllib.loads(text)
    server = config.get("server", {})
    auth = server.get("auth", {})
    store = config.get("store", {})
    cache = config.get("cache", {})
    require(server.get("listen") == "0.0.0.0:8080", "WALGIT must bind its private Service port")
    require(auth.get("mode") == "oidc" and auth.get("anonymous_read") is False,
            "WALGIT must enforce OIDC without anonymous repository access")
    require(auth.get("issuer", "").startswith("https://") and
            bool(auth.get("allowed_emails") or auth.get("allowed_domains")),
            "WALGIT OIDC needs a secure issuer and invite allowlist")
    require(store.get("backend") == "gcs" and store.get("bucket") == dependency["bucket"],
            "WALGIT config must use its locked GCS bucket")
    require(cache.get("dir") == "/var/lib/walgit",
            "WALGIT cache must use its retained PVC")
    match = re.fullmatch(r"([1-9][0-9]*)GiB", cache.get("max_bytes", ""))
    require(cache.get("mode") == "budget" and match is not None and
            int(match.group(1)) * 5 <= dependency["cache_gib"] * 4,
            "WALGIT cache budget must fit within 80% of its PVC")


def check_secret_contract(stack: dict, envs: dict, bridge: dict) -> None:
    """Check cross-service key agreement without printing secret material."""
    def key(value: str, label: str) -> bytes:
        try:
            raw = base64.b64decode(value, validate=True)
        except ValueError as error:
            raise InvalidConfiguration(f"{label} must be base64") from error
        require(len(raw) == 32, f"{label} must decode to 32 bytes")
        return raw

    adam_key = key(envs["adam-runs"]["ADAM_RUNS_ACCEPTANCE_HMAC_KEY"], "Adam acceptance key")
    release_adam_key = key(envs["releases"]["RELEASES_ADAM_ACCEPTANCE_KEY"],
                           "Releases Adam acceptance key")
    require(hmac.compare_digest(adam_key, release_adam_key),
            "Adam and Releases acceptance keys differ")
    horde_key = key(envs["horde"]["HORDE_RUN_ATTESTATION_KEY"], "Horde checkpoint key")
    release_horde_key = key(envs["releases"]["RELEASES_HORDE_ATTESTATION_KEY"],
                            "Releases Horde checkpoint key")
    require(hmac.compare_digest(horde_key, release_horde_key),
            "Horde and Releases checkpoint keys differ")

    adam = envs["adam-runs"]
    public = stack["public_adam"]
    require(adam["ADAM_RUNS_OIDC_ISSUER"] == public["oidc_issuer"] and
            adam["ADAM_RUNS_OIDC_AUDIENCE"] == public["oidc_audience"],
            "Adam Runs OIDC settings differ from the public identity contract")
    require(adam["ADAM_RUNS_OIDC_JWKS_URL"].startswith("https://"),
            "Adam Runs JWKS URL must use HTTPS")
    require(adam["ADAM_RUNS_DATABASE"].startswith("/data/") and
            envs["signals"]["DATABASE_PATH"].startswith("/data/") and
            envs["releases"]["RELEASES_DB"].startswith("/var/lib/releases/"),
            "SQLite paths must reside on their retained PVCs")
    require(envs["releases"]["RELEASES_CONFIG"] == "/etc/releases/config.json",
            "Releases config path must use the mounted Secret")
    require(envs["releases"]["RELEASES_BIND"] == "0.0.0.0:8082",
            "Releases must bind its declared Service port")
    require(len(envs["releases"]["RELEASES_API_TOKEN"].encode()) >= 32,
            "Releases API token must contain at least 32 bytes")
    require(hmac.compare_digest(adam["ADAM_RELEASES_API_TOKEN"],
                                envs["releases"]["RELEASES_API_TOKEN"]),
            "Adam and Releases API tokens differ")

    config = json.loads(base64.b64decode(bridge["data"]["config.json"]))
    projects = config.get("projects", [])
    require(isinstance(projects, list) and bool(projects) and
            all(isinstance(item, dict) and isinstance(item.get("project_id"), str) and
                re.fullmatch(r"[a-f0-9]{64}", item.get("token_sha256", ""))
                for item in projects), "Horde bridge Secret has invalid project token hashes")
    expected = {item["project_id"]: item["token_sha256"] for item in projects}
    require(len(expected) == len(projects), "Horde bridge Secret has duplicate projects")
    tokens = json.loads(adam["ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON"])
    require(isinstance(tokens, dict) and bool(tokens) and set(tokens) <= set(expected),
            "Adam Runs bridge tokens do not match configured projects")
    for project, token in tokens.items():
        require(isinstance(token, str) and len(token.encode()) >= 32 and
                hmac.compare_digest(hashlib.sha256(token.encode()).hexdigest(), expected[project]),
                f"Adam Runs bridge token differs for project {project}")
    bridge_url = adam["ADAM_RUNS_HORDE_BRIDGE_URL"]
    expected_url = f'http://horde-bridge.{stack["cluster"]["namespace"]}.svc.cluster.local:{stack["bridge"]["port"]}'
    require(bridge_url == expected_url, "Adam Runs must call the private Horde bridge Service")


def check_ax(stack: dict) -> None:
    context = stack["cluster"]["kube_context"]
    namespace = stack["cluster"]["ax_namespace"]
    controller = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "deployment", "ax-controller", "-o", "json", output=True))
    require(controller.get("status", {}).get("availableReplicas", 0) >= 1,
            "AX controller has no available replica")
    for service_namespace, service_name in ((namespace, "ax-server"),
                                            (stack["cluster"]["ate_namespace"], "atenet-router")):
        service = json.loads(run("kubectl", "--context", context, "-n", service_namespace,
                                 "get", "service", service_name, "-o", "json", output=True))
        require(service.get("spec", {}).get("type") == "ClusterIP",
                f"{service_name} must remain a private ClusterIP Service")


def check_dependencies(stack: dict, images: dict, before_install: bool = False) -> None:
    context = stack["cluster"]["kube_context"]
    for name, dependency in stack["dependencies"].items():
        if before_install and dependency["mode"] == "bundled":
            continue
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
    if stack["dependencies"]["walgit"]["mode"] == "bundled":
        run("kubectl", "--context", context, "-n", namespace,
            "rollout", "status", "statefulset/walgit", "--timeout=120s")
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
        check_dependencies(stack, images, before_install=True)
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
    except (InvalidConfiguration, OSError, KeyError, ValueError, UnicodeError,
            json.JSONDecodeError, subprocess.CalledProcessError) as error:
        print(f"system: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
