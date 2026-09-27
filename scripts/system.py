#!/usr/bin/env python3
"""Validate and install the digest-pinned GCP control plane.

Configuration contains references to existing Secrets, never their values.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import ipaddress
import json
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
from urllib.error import HTTPError, URLError
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
COMPONENTS = ("adam", "adam-runs", "horde", "releases", "signals")
MOUNTS = {"adam": "/data", "adam-runs": "/runs", "horde": "/data", "releases": "/var/lib/releases", "signals": "/data"}
IMAGE = re.compile(r"[a-z0-9][a-z0-9./_:-]*@sha256:[a-f0-9]{64}\Z")
REVISION = re.compile(r"[a-f0-9]{40}\Z")
DNS = re.compile(r"[a-z][a-z0-9-]{0,61}[a-z0-9]\Z")
GCP_NAME = re.compile(r"[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?\Z")
ENV_KEY = re.compile(r"[A-Z_][A-Z0-9_]*\Z")
SERVICE_ACCOUNT = re.compile(r"[a-z][a-z0-9-]*@[a-z][a-z0-9-]*\.iam\.gserviceaccount\.com\Z")
REQUIRED_SECRET_KEYS = {
    "adam": {"ADAM_APP_ROOT", "ADAM_DB", "ADAM_RUNS_API_URL", "ADAM_RUNS_AGENT_TOKEN",
             "ADAM_RUNS_OIDC_ISSUER", "ADAM_RUNS_OIDC_AUDIENCE",
             "ADAM_RUNS_OIDC_JWKS_URL", "ADAM_RUNS_GRANTS_JSON", "ANTHROPIC_API_KEY"},
    "adam-runs": {
        "ADAM_RUNS_DATABASE", "ADAM_RUNS_OIDC_ISSUER", "ADAM_RUNS_OIDC_AUDIENCE",
        "ADAM_RUNS_OIDC_JWKS_URL", "ADAM_RUNS_GRANTS_JSON",
        "ADAM_RUNS_HORDE_BRIDGE_URL", "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON",
        "ADAM_RUNS_ACCEPTANCE_HMAC_KEY", "ADAM_RUNS_RELEASES_API_URL",
        "ADAM_RUNS_RELEASES_API_TOKEN", "ADAM_RUNS_AGENT_TOKEN",
    },
    "horde": {"HORDE_RUN_ATTESTATION_KEY"},
    "releases": {"RELEASES_API_TOKEN", "RELEASES_HORDE_ATTESTATION_KEY",
                 "RELEASES_ADAM_ACCEPTANCE_KEY", "RELEASES_CONFIG", "RELEASES_DB",
                 "RELEASES_BIND"},
    "signals": {"TENANT_TOKENS_JSON", "DATABASE_PATH"},
}
GOOGLE_ISSUER = "https://accounts.google.com"
GOOGLE_JWKS = "https://www.googleapis.com/oauth2/v3/certs"
BROWSER_SECRET_KEYS = {
    "adam": {"ADAM_BROWSER_PUBLIC_ORIGIN"},
    "adam-runs": {"ADAM_BROWSER_PUBLIC_ORIGIN", "ADAM_BROWSER_GOOGLE_CLIENT_ID",
                  "ADAM_BROWSER_GOOGLE_CLIENT_SECRET"},
}
OPTIONAL_SECRET_KEYS = {
    "adam": BROWSER_SECRET_KEYS["adam"] | {"ADAM_BROWSER_GOOGLE_CLIENT_ID",
                                         "ADAM_BROWSER_GOOGLE_CLIENT_SECRET"},
    "adam-runs": BROWSER_SECRET_KEYS["adam-runs"] | {"ADAM_RUNS_SIGNALS_PROJECT_TOKENS_JSON",
                                                  "ADAM_RUNS_ACTION_POLICIES_JSON"},
    "signals": {"ADAM_INTENTS_BASE_URL", "ADAM_PROJECT_TOKENS_JSON", "POLICY_JSON"},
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
    static_ip_name = public.get("static_ip_name", "")
    managed_certificate_name = public.get("managed_certificate_name", "")
    for key, value in (("static_ip_name", static_ip_name),
                       ("managed_certificate_name", managed_certificate_name)):
        require(isinstance(value, str) and (not value or bool(GCP_NAME.fullmatch(value))),
                f"public_adam.{key} must be empty or a valid resource name")
    tls_secret = public.get("tls_secret", "")
    require(isinstance(tls_secret, str) and bool(tls_secret) != bool(managed_certificate_name),
            "public Adam needs exactly one TLS Secret or managed certificate")
    require(not tls_secret or bool(DNS.fullmatch(tls_secret)), "public Adam needs a TLS Secret")
    require(public.get("oidc_issuer", "").startswith("https://"), "OIDC issuer must use HTTPS")
    require(bool(public.get("oidc_audience")), "OIDC audience is required")
    browser_enabled = public.get("browser_login_enabled", False)
    require(isinstance(browser_enabled, bool), "browser_login_enabled must be a boolean")
    if browser_enabled:
        require(public["oidc_issuer"] == GOOGLE_ISSUER,
                "browser login requires the Google OIDC issuer")
    invited_subjects = public.get("invited_subjects", [])
    require(isinstance(invited_subjects, list) and bool(invited_subjects) and
            all(isinstance(subject, str) and subject and subject != "*"
                for subject in invited_subjects) and
            len(set(invited_subjects)) == len(invited_subjects),
            "invite-only Adam needs explicit OIDC subjects")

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
                                        "tlsSecret": tls_secret,
                                        "staticIpName": static_ip_name,
                                        "managedCertificateName": managed_certificate_name,
                                        "oidcIssuer": public["oidc_issuer"],
                                        "oidcAudience": public["oidc_audience"],
                                        "invitedSubjects": invited_subjects}},
              "components": {},
              "dependencies": {"walgit": {
                  "mode": walgit["mode"],
                  **({"image": dependency_pins["walgit"]["image"],
                      "port": walgit["port"], "configSecret": walgit["config_secret"],
                      "envSecret": walgit["env_secret"], "cacheGi": walgit["cache_gib"],
                      "gcpServiceAccount": walgit["gcp_service_account"]}
                     if walgit["mode"] == "bundled" else {}),
              }}}
    tunnels = stack.get("ax_management_tunnels", {"enabled": False})
    require(isinstance(tunnels, dict) and isinstance(tunnels.get("enabled"), bool),
            "AX management tunnels need an explicit enabled flag")
    values["axManagementTunnels"] = {"enabled": tunnels["enabled"]}
    if tunnels["enabled"]:
        require(all(isinstance(tunnels.get(key), str) and DNS.fullmatch(tunnels[key])
                    for key in ("api_pod", "router_pod")),
                "AX tunnels require exact API and router pod names")
        values["axManagementTunnels"].update({
            "apiPod": tunnels["api_pod"], "routerPod": tunnels["router_pod"]})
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
        if browser_enabled and name in BROWSER_SECRET_KEYS:
            require(BROWSER_SECRET_KEYS[name] <= set(keys),
                    f"{name} required_secret_keys must include browser login keys")
        if not browser_enabled:
            require(not set(keys).intersection(BROWSER_SECRET_KEYS["adam-runs"]),
                    "browser login is disabled but browser Secret keys are declared")
        if name != "adam-runs":
            require(not set(keys).intersection({"ADAM_BROWSER_GOOGLE_CLIENT_ID",
                                               "ADAM_BROWSER_GOOGLE_CLIENT_SECRET"}),
                    "OAuth client credentials belong only in Adam Runs")
        config_secret = config.get("config_secret", "")
        config_mount = config.get("config_mount", "")
        if name == "horde":
            require(config["port"] == 7443 and
                    bool(DNS.fullmatch(config_secret)) and
                    config_mount == "/etc/horde-network",
                    "Horde network needs port 7443 and a Secret mounted at /etc/horde-network")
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
        if name == "releases":
            gcp_account = config.get("gcp_service_account", "")
            require(bool(SERVICE_ACCOUNT.fullmatch(gcp_account)),
                    "Releases needs a GCP Workload Identity service account")
            values["components"][name]["gcpServiceAccount"] = gcp_account
    require(configured["adam"]["port"] == 3000 and
            configured["adam"]["health_path"] == "/eve/v1/health" and
            configured["adam-runs"]["port"] == 8080 and
            configured["adam-runs"]["health_path"] == "/healthz",
            "Adam conversation and Runs hosts must use their verified ports and health paths")
    horde_repos = configured["horde"].get("registered_repositories")
    require(isinstance(configured["horde"].get("repositories_storage_gib"), int) and
            configured["horde"]["repositories_storage_gib"] >= 100,
            "Horde needs a retained repositories PVC of at least 100 GiB")
    require(isinstance(horde_repos, list) and bool(horde_repos),
            "Horde needs at least one registered repository checkout")
    paths = set()
    for repo in horde_repos:
        require(isinstance(repo, dict) and
                isinstance(repo.get("path"), str) and
                repo["path"].startswith("/repos/") and
                ".." not in Path(repo["path"]).parts and
                isinstance(repo.get("remote"), str) and
                repo["remote"].startswith(("https://", "ssh://", "git@")) and
                not any(char.isspace() for char in repo["remote"]),
                "Horde registered repositories need a canonical /repos path and Git remote")
        require(repo["path"] not in paths, "Horde repository paths must be unique")
        paths.add(repo["path"])
    values["components"]["horde"]["repositoriesStorageGi"] = configured["horde"]["repositories_storage_gib"]

    ax = images.get("ax", {})
    require(ax.get("revision") == "d8ed0fe38bceb7842d3c47817d53d16ccdfcb601",
            "unsupported AX revision")
    require(ax.get("substrate_revision") == "672533541dbfcd29084e4de2475267088bda3651",
            "unsupported Substrate revision")
    require(ax.get("controller_patch_sha256") ==
            "e4a120d80c9a9927e37d147528ec4cf95bbc9ae2c34cf1a3b0eda88903aad844",
            "unsupported AX controller patch")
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
    releases_account = stack["components"]["releases"]["gcp_service_account"]
    run("gcloud", "iam", "service-accounts", "describe", releases_account,
        f'--project={cluster["gcp_project"]}', "--format=value(email)", output=True)
    releases_policy = json.loads(run("gcloud", "iam", "service-accounts", "get-iam-policy",
                                    releases_account, f'--project={cluster["gcp_project"]}',
                                    "--format=json", output=True))
    releases_member = (f'serviceAccount:{cluster["gcp_project"]}.svc.id.goog'
                       f'[{cluster["namespace"]}/releases]')
    require(any(binding.get("role") == "roles/iam.workloadIdentityUser" and
                releases_member in binding.get("members", [])
                for binding in releases_policy.get("bindings", [])),
            "Releases Kubernetes ServiceAccount lacks Workload Identity binding")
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


def check_public_address(stack: dict) -> None:
    public = stack.get("public_adam", {})
    name = public.get("static_ip_name", "")
    require(isinstance(name, str) and (not name or bool(GCP_NAME.fullmatch(name))),
            "public_adam.static_ip_name must be empty or a valid resource name")
    if not name:
        return
    project = stack["cluster"]["gcp_project"]
    require(isinstance(project, str) and bool(DNS.fullmatch(project)), "invalid GCP project")
    host = public.get("host", "")
    require(isinstance(host, str) and bool(re.fullmatch(r"[a-z0-9.-]+", host)) and "." in host,
            "public Adam needs a DNS hostname")
    address = json.loads(run("gcloud", "compute", "addresses", "describe", name, "--global",
                             f"--project={project}", "--format=json", output=True))
    require(isinstance(address, dict) and address.get("name") == name and not address.get("region")
            and address.get("addressType") == "EXTERNAL" and address.get("ipVersion") == "IPV4"
            and address.get("networkTier") == "PREMIUM"
            and address.get("status") in {"RESERVED", "IN_USE"},
            "public Adam needs the named global external Premium IPv4 address")
    try:
        expected = str(ipaddress.IPv4Address(address.get("address", "")))
    except ipaddress.AddressValueError as error:
        raise InvalidConfiguration("public Adam static address is not IPv4") from error
    try:
        resolved = {entry[4][0] for entry in socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM)}
    except socket.gaierror as error:
        raise InvalidConfiguration("public Adam DNS cannot be resolved") from error
    require(resolved == {expected}, "public Adam DNS must resolve only to its reserved address")


def check_public_tls(stack: dict) -> None:
    context = stack["cluster"]["kube_context"]
    if stack["public_adam"].get("tls_secret"):
        run("kubectl", "--context", context, "-n", stack["cluster"]["namespace"],
            "get", "secret", stack["public_adam"]["tls_secret"], "-o", "name", output=True)
    else:
        run("kubectl", "--context", context, "get", "crd",
            "managedcertificates.networking.gke.io", "-o", "name", output=True)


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
        if name == "signals":
            require(not keys.intersection({"RELEASES_API_TOKEN", "ADAM_RUNS_RELEASES_API_TOKEN",
                                           "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON"}),
                    "Signals Secret must not hold Releases or Horde credentials")
        if name != "adam-runs":
            require(not keys.intersection({"ADAM_BROWSER_GOOGLE_CLIENT_ID",
                                           "ADAM_BROWSER_GOOGLE_CLIENT_SECRET"}),
                    "OAuth client credentials belong only in Adam Runs")
        missing = set(config.get("required_secret_keys", [])) - keys
        require(not missing, f"{name} Secret is missing keys: {', '.join(sorted(missing))}")
        envs[name] = {key: base64.b64decode(value).decode("utf-8")
                      for key, value in secret.get("data", {}).items()
                      if key in REQUIRED_SECRET_KEYS[name] | OPTIONAL_SECRET_KEYS.get(name, set())}
        if name == "releases":
            require(config.get("config_secret"), "Releases needs its project config Secret")
        if config.get("config_secret"):
            config_secret = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                           "get", "secret", config["config_secret"],
                                           "-o", "json", output=True))
            if name == "horde":
                check_horde_network_secret(config_secret.get("data", {}), namespace)
            if name == "releases":
                encoded = config_secret.get("data", {}).get("config.json", "")
                require(bool(encoded), "Releases config Secret needs config.json")
                try:
                    targets = validate_releases_config(json.loads(base64.b64decode(encoded)))
                except (ValueError, UnicodeDecodeError) as error:
                    raise InvalidConfiguration("Releases config Secret is invalid JSON") from error
                for target_project, account in targets:
                    run("gcloud", "iam", "service-accounts", "describe", account,
                        f"--project={target_project}", "--format=value(email)", output=True)
    check_public_tls(stack)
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


def validate_releases_config(config: dict) -> set[tuple[str, str]]:
    """Require explicit tenant targets and existing identity references."""
    projects = config.get("projects") if isinstance(config, dict) else None
    require(isinstance(projects, list) and bool(projects),
            "Releases config needs at least one tenant project")
    identities = set()
    seen = set()
    for project in projects:
        require(isinstance(project, dict), "Releases project entry must be an object")
        tenant_id, project_id = project.get("tenant_id"), project.get("project_id")
        require(all(isinstance(value, str) and value for value in (tenant_id, project_id)) and
                (tenant_id, project_id) not in seen,
                "Releases tenant/project mappings must be unique and nonempty")
        seen.add((tenant_id, project_id))
        checks = project.get("required_checks")
        require(isinstance(project.get("git_remote"), str) and project["git_remote"] and
                isinstance(project.get("allowed_image_prefix"), str) and
                project["allowed_image_prefix"] and isinstance(checks, list) and
                bool(checks) and all(isinstance(check, list) and bool(check)
                                     for check in checks),
                "Releases project needs Git remote, image prefix, and required checks")
        target = project.get("cloud_run")
        require(isinstance(target, dict), "Releases project needs a Cloud Run target")
        target_project = target.get("project", "")
        require(isinstance(target_project, str) and bool(DNS.fullmatch(target_project)) and
                all(isinstance(target.get(field), str) and target[field]
                    for field in ("region", "service", "preview_service_prefix")) and
                isinstance(target.get("health_url"), str) and
                target["health_url"].startswith("https://"),
                "Releases Cloud Run target needs project, region, service, preview prefix, and HTTPS health URL")
        for field in ("builder_service_account", "deployer_service_account",
                      "runtime_service_account", "preview_runtime_service_account"):
            account = target.get(field, "")
            require(isinstance(account, str) and bool(SERVICE_ACCOUNT.fullmatch(account)),
                    f"Releases target needs a valid {field}")
            identities.add((target_project, account))
    return identities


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


def check_horde_network_secret(data: dict, namespace: str) -> None:
    required = {"network.toml", "runtimes.toml", "ca.pem", "runtime.pem",
                "runtime.key", "issuer.key"}
    require(required <= set(data), "Horde network Secret is missing required files")
    try:
        files = {name: base64.b64decode(data[name], validate=True) for name in required}
        network = tomllib.loads(files["network.toml"].decode("utf-8"))
        runtimes = tomllib.loads(files["runtimes.toml"].decode("utf-8"))
    except (ValueError, UnicodeDecodeError) as error:
        raise InvalidConfiguration("Horde network Secret contains invalid data") from error
    require(all(files.values()), "Horde network Secret files must not be empty")
    require(network.get("provider") == "direct" and network.get("bind") == "@POD_IP@" and
            network.get("port") == 7443 and
            network.get("ca_cert") == "/run/horde-network/tls/ca.pem" and
            network.get("identity_cert") == "/run/horde-network/tls/runtime.pem" and
            network.get("identity_key") == "/run/horde-network/tls/runtime.key",
            "Horde network must bind the Pod IP with its private TLS files")
    host = f"horde.{namespace}.svc.cluster.local"
    require(runtimes.get("controller_address") == "@SERVICE_IP@:7443" and
            runtimes.get("controller_tls_name") == host and
            runtimes.get("issuer_key") == "/run/horde-network/tls/issuer.key" and
            isinstance(runtimes.get("profiles"), dict) and runtimes["profiles"],
            "Horde AX runtime needs the private Service address, issuer, and profiles")


def check_browser_login_contract(stack: dict, envs: dict) -> None:
    """Validate the optional browser flow without revealing credential values."""
    public = stack["public_adam"]
    conversation, runs = envs["adam"], envs["adam-runs"]
    browser_keys = BROWSER_SECRET_KEYS["adam-runs"]
    require(not any(browser_keys.difference(BROWSER_SECRET_KEYS["adam"]).intersection(env)
                    for name, env in envs.items() if name != "adam-runs"),
            "OAuth client credentials belong only in Adam Runs")
    if not public.get("browser_login_enabled", False):
        require(not browser_keys.intersection(conversation) and
                not browser_keys.intersection(runs),
                "browser login is disabled but browser environment keys are configured")
        return
    for name, keys in BROWSER_SECRET_KEYS.items():
        require(all(isinstance(envs[name].get(key), str) and envs[name][key].strip()
                    for key in keys), f"{name} browser login settings are incomplete")
        require(envs[name]["ADAM_BROWSER_PUBLIC_ORIGIN"] == f'https://{public["host"]}',
                f"{name} browser origin must equal the public Adam HTTPS origin")
        require(envs[name].get("ADAM_RUNS_OIDC_ISSUER") == GOOGLE_ISSUER and
                envs[name].get("ADAM_RUNS_OIDC_JWKS_URL") == GOOGLE_JWKS,
                f"{name} browser login requires Google's issuer and official JWKS")
        require(envs[name].get("ADAM_RUNS_OIDC_AUDIENCE") ==
                runs["ADAM_BROWSER_GOOGLE_CLIENT_ID"] == public["oidc_audience"],
                f"{name} Google client ID must match the configured OIDC audience")


def check_secret_contract(stack: dict, envs: dict, bridge: dict) -> None:
    """Check cross-service key agreement without printing secret material."""
    def key(value: str, label: str) -> bytes:
        try:
            raw = base64.b64decode(value, validate=True)
        except ValueError as error:
            raise InvalidConfiguration(f"{label} must be base64") from error
        require(len(raw) == 32, f"{label} must decode to 32 bytes")
        return raw

    check_browser_login_contract(stack, envs)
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
    conversation = envs["adam"]
    public = stack["public_adam"]
    require(adam["ADAM_RUNS_OIDC_ISSUER"] == public["oidc_issuer"] and
            adam["ADAM_RUNS_OIDC_AUDIENCE"] == public["oidc_audience"],
            "Adam Runs OIDC settings differ from the public identity contract")
    require(adam["ADAM_RUNS_OIDC_JWKS_URL"].startswith("https://"),
            "Adam Runs JWKS URL must use HTTPS")
    for key_name in ("ADAM_RUNS_OIDC_ISSUER", "ADAM_RUNS_OIDC_AUDIENCE",
                     "ADAM_RUNS_OIDC_JWKS_URL", "ADAM_RUNS_GRANTS_JSON"):
        require(hmac.compare_digest(conversation[key_name], adam[key_name]),
                f"Adam conversation and Runs settings differ: {key_name}")
    try:
        grants = json.loads(adam["ADAM_RUNS_GRANTS_JSON"])
    except json.JSONDecodeError as error:
        raise InvalidConfiguration("Adam grants must be valid JSON") from error
    allowed_roles = {"reader", "contributor", "operator", "release", "approver", "routine-policy"}
    require(isinstance(grants, list) and bool(grants) and all(
        isinstance(item, dict) and
        all(isinstance(item.get(field), str) and item[field] and item[field] != "*"
            for field in ("subject", "tenant_id", "project_id")) and
        isinstance(item.get("roles"), list) and bool(item["roles"]) and
        all(isinstance(role, str) for role in item["roles"]) and
        set(item["roles"]) <= allowed_roles
        for item in grants),
        "Adam grants need explicit subject, tenant, project, and allowed roles")
    require({item["subject"] for item in grants} == set(public["invited_subjects"]),
            "Adam grants must match invited OIDC subjects")
    require(conversation["ADAM_APP_ROOT"] == "/app" and
            conversation["ADAM_DB"] == "/data/adam.db" and
            bool(conversation["ANTHROPIC_API_KEY"]),
            "Adam conversation needs its app root, retained database, and model key")
    require(conversation["ADAM_RUNS_API_URL"] == "http://127.0.0.1:8080" and
            len(conversation["ADAM_RUNS_AGENT_TOKEN"].encode()) >= 32 and
            hmac.compare_digest(conversation["ADAM_RUNS_AGENT_TOKEN"],
                                adam["ADAM_RUNS_AGENT_TOKEN"]),
            "Adam conversation must call its local Runs API with a shared agent token")
    require(adam["ADAM_RUNS_DATABASE"] == "/runs/runs.db" and
            envs["signals"]["DATABASE_PATH"].startswith("/data/") and
            envs["releases"]["RELEASES_DB"].startswith("/var/lib/releases/"),
            "SQLite paths must reside on their retained PVCs")
    require(envs["releases"]["RELEASES_CONFIG"] == "/etc/releases/config.json",
            "Releases config path must use the mounted Secret")
    require(envs["releases"]["RELEASES_BIND"] == "0.0.0.0:8082",
            "Releases must bind its declared Service port")
    require(len(envs["releases"]["RELEASES_API_TOKEN"].encode()) >= 32,
            "Releases API token must contain at least 32 bytes")
    require(hmac.compare_digest(adam["ADAM_RUNS_RELEASES_API_TOKEN"],
                                envs["releases"]["RELEASES_API_TOKEN"]),
            "Adam and Releases API tokens differ")
    expected_releases_url = f'http://releases.{stack["cluster"]["namespace"]}.svc.cluster.local:8082'
    require(adam["ADAM_RUNS_RELEASES_API_URL"] == expected_releases_url,
            "Adam Runs must call the private Releases Service")
    check_signals_intents(stack, envs)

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


def check_signals_intents(stack: dict, envs: dict) -> None:
    signals, adam = envs["signals"], envs["adam-runs"]
    signal_keys = ("ADAM_INTENTS_BASE_URL", "ADAM_PROJECT_TOKENS_JSON")
    adam_keys = ("ADAM_RUNS_SIGNALS_PROJECT_TOKENS_JSON", "ADAM_RUNS_ACTION_POLICIES_JSON")
    if not any(key in signals for key in signal_keys) and not any(key in adam for key in adam_keys):
        return
    require(all(key in signals for key in signal_keys + ("POLICY_JSON",)) and
            all(key in adam for key in adam_keys),
            "Signals action intents need paired private URL, project tokens, and policies")
    expected_url = f'http://adam-runs.{stack["cluster"]["namespace"]}.svc.cluster.local:8080'
    require(signals["ADAM_INTENTS_BASE_URL"] == expected_url,
            "Signals must send intents to the private Adam Runs Service")

    def token_index(value: str) -> dict[tuple[str, str], str]:
        entries = json.loads(value)
        require(isinstance(entries, list) and bool(entries),
                "Signals project tokens need a nonempty array")
        tokens = {}
        for entry in entries:
            require(isinstance(entry, dict) and
                    all(isinstance(entry.get(key), str) and entry[key]
                        for key in ("tenant_id", "project_id", "token")) and
                    len(entry["token"].encode()) >= 32,
                    "Signals project tokens need tenant, project, and 32-byte token")
            identity = (entry["tenant_id"], entry["project_id"])
            require(identity not in tokens, "Signals project tokens have duplicate projects")
            tokens[identity] = entry["token"]
        return tokens

    incoming = token_index(signals["ADAM_PROJECT_TOKENS_JSON"])
    accepted = token_index(adam["ADAM_RUNS_SIGNALS_PROJECT_TOKENS_JSON"])
    require(incoming.keys() == accepted.keys() and all(
        hmac.compare_digest(value, accepted[key]) for key, value in incoming.items()),
        "Signals and Adam Runs project intent tokens differ")
    dispatched = json.loads(signals["POLICY_JSON"]).get("dispatch_rules", [])
    policies = json.loads(adam["ADAM_RUNS_ACTION_POLICIES_JSON"])
    require(isinstance(dispatched, list) and bool(dispatched) and
            isinstance(policies, list) and bool(policies),
            "Signals intents need explicit dispatch and Adam action policies")
    fields = ("tenant_id", "project_id", "policy_id", "kind", "repo")
    require(all(isinstance(item, dict) and all(isinstance(item.get(field), str)
                for field in fields) for item in dispatched + policies),
            "Signals intent policies have invalid fields")
    allowed = {tuple(item[field] for field in fields) for item in policies}
    require(all(tuple(item[field] for field in fields) in allowed for item in dispatched),
            "Signals dispatch policy is not authorized by Adam Runs")
    registered = {repo["path"] for repo in stack["components"]["horde"]["registered_repositories"]}
    require(all(item["repo"] in registered for item in dispatched + policies),
            "Signals and Adam action policy repos must be registered on Horde")


def check_ax(stack: dict, images: dict) -> None:
    context = stack["cluster"]["kube_context"]
    namespace = stack["cluster"]["ax_namespace"]
    deployments = (("ax-controller", "controller_image", "controller"),
                   ("ax-server", "server_image", "server"),
                   (stack["cluster"]["ax_worker_pool"], "worker_image", "worker"))
    for deployment_name, pin_name, label in deployments:
        deployment = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                    "get", "deployment", deployment_name, "-o", "json",
                                    output=True))
        require(deployment.get("status", {}).get("availableReplicas", 0) >= 1,
                f"AX {label} has no available replica")
        running_images = {container.get("image") for container in
                          deployment.get("spec", {}).get("template", {}).get("spec", {})
                          .get("containers", [])}
        require(images["ax"][pin_name] in running_images,
                f"AX {label} image does not match the lock")
    for service_namespace, service_name in ((namespace, "ax-server"),
                                            (stack["cluster"]["ate_namespace"], "atenet-router")):
        service = json.loads(run("kubectl", "--context", context, "-n", service_namespace,
                                 "get", "service", service_name, "-o", "json", output=True))
        require(service.get("spec", {}).get("type") == "ClusterIP",
                f"{service_name} must remain a private ClusterIP Service")
    tunnels = stack.get("ax_management_tunnels", {})
    if tunnels.get("enabled"):
        check_ax_tunnel_targets(stack)


def check_ax_tunnel_targets(stack: dict) -> None:
    context = stack["cluster"]["kube_context"]
    tunnels = stack["ax_management_tunnels"]
    for namespace, service, pod_key in (
            (stack["cluster"]["ax_namespace"], "ax-server", "api_pod"),
            (stack["cluster"]["ate_namespace"], "atenet-router", "router_pod")):
        slices = json.loads(run("kubectl", "--context", context, "-n", namespace,
                                "get", "endpointslices", "-l",
                                f"kubernetes.io/service-name={service}",
                                "-o", "json", output=True))
        require(any(endpoint.get("conditions", {}).get("ready") is True and
                    endpoint.get("targetRef", {}).get("kind") == "Pod" and
                    endpoint["targetRef"].get("name") == tunnels[pod_key] and
                    any(port.get("port") == 8080 for port in item.get("ports", []))
                    for item in slices.get("items", [])
                    for endpoint in item.get("endpoints", [])),
                f"AX tunnel target must be a ready {service} endpoint on port 8080")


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
        if name == "adam-runs":
            continue
        run("kubectl", "--context", context, "-n", namespace,
            "rollout", "status", f"statefulset/{name}", "--timeout=120s")
    for name in COMPONENTS:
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
    check_anonymous_rejection(context, namespace, "adam", 3000, "/eve/v1/info")
    check_anonymous_rejection(context, namespace, "adam-runs", 8080,
                              "/adam/v1/runs/test?tenant_id=test&project_id=test")
    for repo in stack["components"]["horde"]["registered_repositories"]:
        remote = run("kubectl", "--context", context, "-n", namespace, "exec",
                     "horde-0", "-c", "horde", "--", "git", "-C", repo["path"],
                     "remote", "get-url", "origin", output=True)
        require(remote == repo["remote"],
                f"Horde registered repository {repo['path']} has the wrong origin")
    check_ax(stack, images)
    check_dependencies(stack, images)


def check_anonymous_rejection(context: str, namespace: str, service: str,
                              remote_port: int, path: str) -> None:
    """Verify the protected route itself refuses an anonymous request."""
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        local_port = listener.getsockname()[1]
    command = ["kubectl", "--context", context, "-n", namespace, "port-forward",
               f"service/{service}", f"127.0.0.1:{local_port}:{remote_port}"]
    process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            require(process.poll() is None, f"{service} authentication canary port-forward failed")
            try:
                with urlopen(f"http://127.0.0.1:{local_port}{path}", timeout=1) as response:
                    raise InvalidConfiguration(
                        f"{service} protected route returned {response.status} to an anonymous request")
            except HTTPError as error:
                require(error.code == 401,
                        f"{service} protected route returned {error.code}, expected 401")
                return
            except URLError:
                time.sleep(0.2)
        raise InvalidConfiguration(f"{service} authentication canary timed out")
    finally:
        process.terminate()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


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
        check_public_address(stack)
        if args.action == "status":
            status(stack, images)
            print("Control-plane workloads and private AX endpoints are ready")
            return 0
        check_secrets(stack)
        check_ax(stack, images)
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
