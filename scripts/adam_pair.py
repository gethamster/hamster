#!/usr/bin/env python3
"""Render/deploy private Adam and Runs; attach the owned edge after private checks.

Requires two operator-supplied 0600 JSON environment files and existing Secrets.
Manifests contain Secret references only. Full-stack readiness is never changed.
"""
from __future__ import annotations

import argparse
import base64
import copy
import hmac
import http.client
import json
import os
from pathlib import Path
import re
import socket
import stat
import subprocess
import sys
import time
from urllib.parse import parse_qs, urlsplit

import yaml
import adam_edge
import system

ROOT = Path(__file__).resolve().parents[1]
PAIR = ("adam", "adam-runs")
RUN_SUBMISSION_SOURCES: frozenset[str] = frozenset()  # Populate only with published, verified source revisions.
DELIVERY = {"ADAM_RUNS_HORDE_BRIDGE_URL", "ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON", "ADAM_RUNS_PROJECT_REPOSITORIES_JSON"}
IDENTITY = {"ADAM_RUNS_OIDC_ISSUER", "ADAM_RUNS_OIDC_AUDIENCE", "ADAM_RUNS_OIDC_JWKS_URL", "ADAM_RUNS_GRANTS_JSON", "ADAM_RUNS_AGENT_TOKEN", "ADAM_BROWSER_PUBLIC_ORIGIN"}
REQUIRED = {"adam": IDENTITY | {"ADAM_APP_ROOT", "ADAM_DB", "ADAM_RUNS_API_URL", "ANTHROPIC_API_KEY"}, "adam-runs": IDENTITY | {"ADAM_RUNS_DATABASE", "ADAM_RUNS_BIND", "ADAM_RUNS_ACCEPTANCE_HMAC_KEY", "ADAM_BROWSER_GOOGLE_CLIENT_ID", "ADAM_BROWSER_GOOGLE_CLIENT_SECRET"}}


def read_private(path: Path) -> dict:
    def unique(pairs):
        value = {}
        for key, item in pairs:
            system.require(key not in value, "environment file contains duplicate settings")
            value[key] = item
        return value
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        info = os.fstat(stream.fileno())
        system.require(stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o600 and info.st_size <= 65536, "environment file must be regular, private 0600 and bounded")
        raw = stream.read(65537)
        system.require(len(raw) <= 65536, "environment file exceeded its bound")
    try:
        value = json.loads(raw, object_pairs_hook=unique)
    except (ValueError, UnicodeError) as error:
        raise system.InvalidConfiguration("environment file is not valid JSON") from error
    system.require(isinstance(value, dict) and all(isinstance(k, str) and isinstance(v, str) for k, v in value.items()), "environment file must contain string settings")
    return value


def validate(stack: dict, images: dict, envs: dict) -> None:
    adam_edge.render(stack)
    system.require(stack["cluster"].get("system_node_pool") == "system-workloads", "private pair requires the system-workloads node pool")
    system.require(stack["public_adam"].get("browser_login_enabled") is True, "private pair requires browser authentication")
    pins = system.read_json(ROOT / "images.lock.example.json")["components"]
    names = []
    for name in PAIR:
        system.require(images.get("components", {}).get(name) == pins[name], "pair images must match the reviewed published digest pins")
        secret = stack.get("components", {}).get(name, {}).get("existing_secret", "")
        system.require(isinstance(secret, str) and adam_edge.NAME.fullmatch(secret), "pair requires existing environment Secret names")
        names.append(secret)
        env = envs.get(name, {})
        system.require(isinstance(env, dict) and (set(env) == REQUIRED[name] or (name == "adam-runs" and set(env) == REQUIRED[name] | DELIVERY)) and all(isinstance(v, str) and v.strip() for v in env.values()), "pair environment is incomplete or contains unsupported downstream settings")
    system.require(names[0] != names[1], "conversation and Runs Secrets must be separate")
    conversation, runs = envs["adam"], envs["adam-runs"]
    for key in IDENTITY:
        system.require(hmac.compare_digest(conversation[key], runs[key]), "conversation and Runs identity settings differ")
    system.require(len(runs["ADAM_RUNS_AGENT_TOKEN"].encode()) >= 32, "sidecar token must contain at least 32 bytes")
    system.require(conversation["ADAM_APP_ROOT"] == "/app" and conversation["ADAM_DB"] == "/data/adam.db" and conversation["ADAM_RUNS_API_URL"] == "http://127.0.0.1:8080" and runs["ADAM_RUNS_DATABASE"] == "/runs/runs.db" and runs["ADAM_RUNS_BIND"] == "0.0.0.0:8080", "pair must use retained data paths and its local sidecar")
    try:
        signing = base64.b64decode(runs["ADAM_RUNS_ACCEPTANCE_HMAC_KEY"], validate=True)
        grants = json.loads(runs["ADAM_RUNS_GRANTS_JSON"])
    except ValueError as error:
        raise system.InvalidConfiguration("pair signing key or grants are invalid") from error
    system.require(len(signing) == 32, "acceptance signing key must decode to 32 bytes")
    system.require(isinstance(grants, list) and bool(grants) and all(isinstance(g, dict) and isinstance(g.get("subject"), str) and re.fullmatch(r"[0-9]{10,30}", g["subject"]) and all(isinstance(g.get(k), str) and re.fullmatch(r"[A-Za-z0-9_-]{1,128}", g[k]) for k in ("tenant_id", "project_id")) and isinstance(g.get("roles"), list) and bool(g["roles"]) and all(isinstance(r, str) and r in {"reader", "contributor", "operator"} for r in g["roles"]) for g in grants), "pair needs explicit Google subject, tenant/project and investigation roles")
    system.require({g["subject"] for g in grants} == set(stack["public_adam"].get("invited_subjects", [])), "grants must match configured invitations")
    system.check_browser_login_contract(stack, envs)
    if DELIVERY & set(runs):
        system.require(images["components"]["adam-runs"]["source_revision"] in RUN_SUBMISSION_SOURCES, "Delivery submission requires a published verified capable Runs image")
        validate_delivery(stack, runs, grants)


def validate_delivery(stack: dict, runs: dict, grants: list) -> None:
    def unique(pairs):
        value = {}
        for key, item in pairs:
            system.require(key not in value, "Delivery configuration has duplicate fields")
            value[key] = item
        return value
    namespace = stack["cluster"].get("namespace", "hamster-system")
    port = stack.get("bridge", {}).get("port", 8090)
    expected_url = f"https://horde-bridge.{namespace}.svc.cluster.local:{port}"
    system.require(runs["ADAM_RUNS_HORDE_BRIDGE_URL"] == expected_url, "Delivery requires the configured private HTTPS bridge origin")
    try:
        tokens = json.loads(runs["ADAM_RUNS_HORDE_PROJECT_TOKENS_JSON"], object_pairs_hook=unique)
        repos = json.loads(runs["ADAM_RUNS_PROJECT_REPOSITORIES_JSON"], object_pairs_hook=unique)
    except (ValueError, UnicodeError) as error:
        raise system.InvalidConfiguration("Delivery configuration is not valid JSON") from error
    system.require(isinstance(tokens, dict) and 0 < len(tokens) <= 1024 and all(isinstance(k, str) and re.fullmatch(r"[A-Za-z0-9_-]{1,128}", k) and isinstance(v, str) and re.fullmatch(r"[!-~]{32,4096}", v) is not None for k, v in tokens.items()), "Delivery project credentials are invalid")
    system.require(isinstance(repos, list) and 0 < len(repos) <= 1024, "Delivery requires approved project repositories")
    registered_entries = stack["components"]["horde"].get("registered_repositories", [])
    system.require(isinstance(registered_entries, list) and all(isinstance(entry, dict) and isinstance(entry.get("path"), str) for entry in registered_entries), "Delivery registered repository entries are invalid")
    registered = {entry["path"] for entry in registered_entries}
    allowed = {(g["tenant_id"], g["project_id"]) for g in grants if set(g["roles"]) & {"contributor", "operator"}}
    projects = set()
    for repo in repos:
        system.require(isinstance(repo, dict) and set(repo) == {"tenant_id", "project_id", "repo"} and all(isinstance(v, str) for v in repo.values()), "Delivery repository entry is invalid")
        scope = (repo["tenant_id"], repo["project_id"])
        path = repo["repo"]
        system.require(scope in allowed and repo["project_id"] not in projects, "Delivery repository requires a unique authorized project")
        system.require(0 < len(path) <= 1024 and path.startswith("/") and "\x00" not in path and ".." not in Path(path).parts and path in registered, "Delivery repository must be an approved registered absolute path")
        projects.add(repo["project_id"])
    system.require(set(tokens) == projects, "Delivery credentials must match approved repository projects")


def render(stack: dict, images: dict, envs: dict) -> dict:
    validate(stack, images, envs)
    values = {"global": {"namespace": "hamster-system", "systemNodePool": "system-workloads", "publicAdam": {"enabled": False}}, "components": {name: {"image": images["components"][name]["image"], "port": 3000 if name == "adam" else 8080, "healthPath": "/" if name == "adam" else "/healthz", "existingSecret": stack["components"][name]["existing_secret"], "storageGi": 20, "dataMount": "/data" if name == "adam" else "/runs"} for name in PAIR}}
    # Values contain references, never credentials. Pass them over stdin.
    raw = command(["helm", "template", "hamster-system", str(ROOT / "charts/system"), "--namespace", "hamster-system", "--values", "-"], json.dumps(values))
    docs = [d for d in yaml.safe_load_all(raw) if d and (d["kind"], d["metadata"]["name"]) in {("StatefulSet", "adam"), ("NetworkPolicy", "adam-ingress")}]
    system.require(len(docs) == 2, "pair chart rendered unexpected resources")
    state = next(d for d in docs if d["kind"] == "StatefulSet")
    pod = state["spec"]["template"]["spec"]; pod["automountServiceAccountToken"] = False
    for container in pod["containers"]:
        container["securityContext"] = {"allowPrivilegeEscalation": False, "capabilities": {"drop": ["ALL"]}}
    policy = next(d for d in docs if d["kind"] == "NetworkPolicy")
    policy["metadata"]["name"] = "adam-private-ingress"
    policy["spec"]["ingress"] = [{"ports": [{"protocol": "TCP", "port": 3000}]}]
    service = {"apiVersion": "v1", "kind": "Service", "metadata": {"name": "adam-private", "labels": copy.deepcopy(state["metadata"]["labels"])}, "spec": {"type": "ClusterIP", "selector": copy.deepcopy(state["spec"]["selector"]["matchLabels"]), "ports": [{"name": "http", "port": 3000, "targetPort": "http", "protocol": "TCP"}]}}
    for d in [*docs, service]:
        d["metadata"]["namespace"] = "hamster-system"
        d["metadata"]["annotations"] = {"meta.helm.sh/release-name": "hamster-system", "meta.helm.sh/release-namespace": "hamster-system"}
    return {"apiVersion": "v1", "kind": "List", "items": [*docs, service]}


def command(args: list[str], payload: str | None = None) -> str:
    result = subprocess.run(args, input=payload, capture_output=True, text=True, timeout=180)
    system.require(result.returncode == 0, "pair command failed; diagnostics suppressed")
    return result.stdout.strip()


def prefix(stack: dict) -> list[str]:
    return ["kubectl", "--context", stack["cluster"]["kube_context"], "-n", "hamster-system"]


def get(stack: dict, kind: str, name: str) -> dict:
    try: value = json.loads(command([*prefix(stack), "get", kind, name, "-o", "json"]))
    except ValueError as error: raise system.InvalidConfiguration("pair resource response is malformed") from error
    system.require(isinstance(value, dict), "pair resource response must be an object")
    return value


def check_edge(stack: dict, active: bool = False) -> dict:
    resources = []
    for desired in adam_edge.render(stack)["items"]:
        current = get(stack, desired["kind"], desired["metadata"]["name"])
        system.require(adam_edge.identical_bootstrap(current, desired), "edge must remain the exact Helm-owned closed bootstrap")
        resources.append(current)
    if active:
        system.require(resources[0].get("status", {}).get("certificateStatus") == "Active" and bool(resources[1].get("status", {}).get("loadBalancer", {}).get("ingress")), "edge certificate and ingress must be active")
    return resources[-1]


def check_env_secrets(stack: dict, envs: dict) -> None:
    for name in PAIR:
        secret = get(stack, "secret", stack["components"][name]["existing_secret"])
        try: current = {k: base64.b64decode(v, validate=True).decode() for k, v in secret.get("data", {}).items()}
        except (ValueError, UnicodeError) as error: raise system.InvalidConfiguration("pair Secret has invalid data") from error
        system.require(set(current) == set(envs[name]) and all(hmac.compare_digest(current[k], v) for k, v in envs[name].items()), "existing Secret differs from supplied private environment")


def deploy(stack: dict, images: dict, envs: dict) -> None:
    manifest = render(stack, images, envs)
    check_edge(stack); check_env_secrets(stack, envs)
    for desired in manifest["items"]:
        raw = command([*prefix(stack), "get", desired["kind"], desired["metadata"]["name"], "--ignore-not-found", "-o", "json"])
        if raw:
            current = json.loads(raw).get("metadata", {})
            system.require(current.get("labels", {}).get("app.kubernetes.io/managed-by") == "Helm" and current.get("annotations", {}).get("meta.helm.sh/release-name") == "hamster-system" and current.get("annotations", {}).get("meta.helm.sh/release-namespace") == "hamster-system", "private resource is not owned by the intended Helm release")
    command([*prefix(stack), "apply", "-f", "-"], json.dumps(manifest))
    command([*prefix(stack), "rollout", "status", "statefulset/adam", "--timeout=120s"])


def verify_http(request, stack: dict) -> None:
    for path, headers in [("/auth/session", {}), ("/eve/v1/info", {}), ("/auth/session", {"Cookie": "__Host-adam-session=malformed"}), ("/auth/callback?code=invalid&state=invalid", {})]:
        status, _ = request(path, headers)
        system.require(status == 401, "private anonymous, malformed session and callback requests must be denied")
    status, headers = request("/auth/login", {})
    location = urlsplit(headers.get("location", "")); q = parse_qs(location.query)
    expected = {"client_id": stack["public_adam"]["oidc_audience"], "redirect_uri": f'https://{stack["public_adam"]["host"]}/auth/callback', "response_type": "code", "scope": "openid", "code_challenge_method": "S256"}
    system.require(status == 303 and location.scheme == "https" and location.netloc == "accounts.google.com" and location.path == "/o/oauth2/v2/auth" and all(q.get(k) == [v] for k, v in expected.items()) and all(len(q.get(k, [""])[0]) >= 32 for k in ("state", "nonce", "code_challenge")), "Google authorization redirect must use the exact client, callback and PKCE contract")


def check_pod_spec(actual: dict, expected: dict) -> None:
    for field in ("nodeSelector", "securityContext", "automountServiceAccountToken"):
        system.require(actual.get(field) == expected[field], "deployed pod placement or security differs")
    system.require(not actual.get("initContainers") and not actual.get("hostNetwork") and not actual.get("hostPID") and not actual.get("hostIPC") and actual.get("serviceAccountName", "default") == "default", "deployed pod has unsupported execution overrides")
    containers = actual.get("containers", [])
    system.require(isinstance(containers, list) and len(containers) == 2 and {c.get("name") for c in containers} == set(PAIR), "deployed pair container set differs")
    for reviewed in expected["containers"]:
        current = next(c for c in containers if c["name"] == reviewed["name"])
        system.require(not any(current.get(k) for k in ("env", "command", "args")), "deployed container has unsupported environment or command overrides")
        for field in ("image", "imagePullPolicy", "envFrom", "volumeMounts", "securityContext"):
            system.require(current.get(field) == reviewed[field], "deployed container image, credential references, mounts or security differs")
        ports = [{k:v for k,v in p.items() if k != "protocol" or v != "TCP"} for p in current.get("ports", [])]
        system.require(ports == reviewed["ports"], "deployed container ports differ")


def check_runtime(stack: dict, images: dict, envs: dict) -> None:
    manifest = render(stack, images, envs)["items"]
    reviewed = next(d for d in manifest if d["kind"] == "StatefulSet")
    private = next(d for d in manifest if d["kind"] == "Service")
    service = get(stack, "service", "adam-private")
    system.require(adam_edge.identical_bootstrap(service, private), "private Service does not select the reviewed Adam pair")
    state = get(stack, "statefulset", "adam")
    expected_selector = reviewed["spec"]["selector"]
    system.require(state.get("spec", {}).get("selector") == expected_selector, "deployed StatefulSet selector differs")
    check_pod_spec(state["spec"]["template"]["spec"], reviewed["spec"]["template"]["spec"])
    claims = state["spec"].get("volumeClaimTemplates", [])
    system.require(len(claims) == 2 and {c["metadata"]["name"] for c in claims} == {"data", "runs-data"} and all(c["spec"].get("accessModes") == ["ReadWriteOnce"] and c["spec"].get("resources", {}).get("requests", {}).get("storage") == "20Gi" for c in claims), "deployed retained claims differ")
    status = state.get("status", {})
    revision = status.get("updateRevision")
    system.require(status.get("readyReplicas") == 1 and status.get("observedGeneration") == state.get("metadata", {}).get("generation") and revision and revision == status.get("currentRevision"), "pair must be ready at the current reviewed revision")
    pod = get(stack, "pod", "adam-0")
    system.require(pod.get("metadata", {}).get("ownerReferences") == [{"apiVersion":"apps/v1", "kind":"StatefulSet", "name":"adam", "uid":state["metadata"]["uid"], "controller":True, "blockOwnerDeletion":True}] and pod.get("metadata", {}).get("labels", {}).get("controller-revision-hash") == revision, "ready pod does not belong to the reviewed current revision")
    check_pod_spec(pod.get("spec", {}), reviewed["spec"]["template"]["spec"])
    volumes = pod["spec"].get("volumes", [])
    system.require(len(volumes) == 2 and {v.get("name"):v.get("persistentVolumeClaim") for v in volumes} == {"data":{"claimName":"data-adam-0"}, "runs-data":{"claimName":"runs-data-adam-0"}}, "ready pod PVC mounts differ")
    actual = pod.get("status", {}).get("containerStatuses", [])
    system.require(pod.get("status", {}).get("phase") == "Running" and len(actual) == 2 and {c.get("name") for c in actual} == set(PAIR), "reviewed pod is not running both containers")
    for c in actual:
        digest = images["components"][c["name"]]["image"].split("@",1)[1]
        system.require(c.get("ready") is True and c.get("imageID", "").split("@")[-1] == digest, "ready container resolved image digest differs")


def private_canary(stack: dict) -> None:
    state = get(stack, "statefulset", "adam")
    system.require(state.get("status", {}).get("readyReplicas") == 1 and state.get("status", {}).get("observedGeneration") == state.get("metadata", {}).get("generation"), "private Adam pair must be ready at its current generation")
    with socket.socket() as listener: listener.bind(("127.0.0.1", 0)); port = listener.getsockname()[1]
    process = subprocess.Popen([*prefix(stack), "port-forward", "--address=127.0.0.1", "service/adam-private", f"{port}:3000"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic()+10
        while True:
            system.require(process.poll() is None and time.monotonic() < deadline, "private canary port-forward failed")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=1): break
            except OSError: time.sleep(0.1)
        def request(path, headers):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            try:
                conn.request("GET", path, headers=headers); response = conn.getresponse()
                system.require(len(response.read(8193)) <= 8192, "private canary response exceeded its bound")
                return response.status, {k.lower(): v for k,v in response.getheaders()}
            finally: conn.close()
        verify_http(request, stack)
    finally:
        process.terminate()
        try: process.wait(timeout=3)
        except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=3)


def attach(stack: dict, images: dict, envs: dict) -> None:
    validate(stack, images, envs); system.check_public_address(stack)
    service = check_edge(stack, active=True); check_env_secrets(stack, envs)
    check_runtime(stack, images, envs); private_canary(stack)
    ops = [{"op":"test", "path":"/metadata/resourceVersion", "value": service["metadata"]["resourceVersion"]}, {"op":"test", "path":"/spec/selector", "value":{"hamster.system/adam-edge-bootstrap":"closed"}}, {"op":"replace", "path":"/spec/selector", "value":{"app.kubernetes.io/part-of":"hamster-system", "app.kubernetes.io/name":"adam"}}]
    command([*prefix(stack), "patch", "service", "adam", "--type=json", "--patch-file=/dev/stdin"], json.dumps(ops))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("render", "deploy", "attach"))
    parser.add_argument("--stack", required=True, type=Path)
    parser.add_argument("--images", type=Path, default=ROOT/"images.lock.example.json")
    parser.add_argument("--conversation-env", required=True, type=Path)
    parser.add_argument("--runs-env", required=True, type=Path)
    args = parser.parse_args()
    try:
        stack, images = system.read_json(args.stack), system.read_json(args.images)
        envs = {"adam": read_private(args.conversation_env), "adam-runs": read_private(args.runs_env)}
        if args.action == "render": print(json.dumps(render(stack, images, envs), indent=2))
        else:
            (deploy if args.action == "deploy" else attach)(stack, images, envs)
            print(f"Adam pair {args.action} completed; full-stack readiness and live invite canary remain separate")
        return 0
    except (system.InvalidConfiguration, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        print("adam-pair: validation or operation failed; private diagnostics suppressed", file=sys.stderr)
        return 1


if __name__ == "__main__": raise SystemExit(main())
