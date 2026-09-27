#!/usr/bin/env python3
"""Render a closed Adam certificate edge, or explicitly prepare it.

Usage: adam_edge.py [render|prepare] --stack STACK.json
Render is local and makes no writes. Prepare validates the reserved address and
DNS through the Google Cloud CLI, inspects existing resources, and creates only
missing network resources. It never installs applications or reads credentials.
The Service selector stays closed until a separately checked Adam-pair attachment
or the gated full Helm install. An explicit health check uses Adam's port3000.
"""
from __future__ import annotations

import argparse
import copy
import ipaddress
import json
import re
import subprocess
import sys
from pathlib import Path

import system

NAMESPACE = "hamster-system"
NAME = re.compile(r"[a-z][a-z0-9-]{0,61}[a-z0-9]\Z|[a-z]\Z")
HOST = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\Z")


def render(stack: dict) -> dict:
    cluster, public = stack.get("cluster", {}), stack.get("public_adam", {})
    system.require(isinstance(cluster, dict) and isinstance(public, dict),
                   "cluster and public_adam must be objects")
    for key in ("gcp_project", "name", "zone"):
        system.require(isinstance(cluster.get(key), str) and NAME.fullmatch(cluster[key]),
                       f"cluster.{key} must be explicit")
    expected = f'gke_{cluster["gcp_project"]}_{cluster["zone"]}_{cluster["name"]}'
    system.require(cluster.get("kube_context") == expected, "explicit kube_context does not match cluster")
    system.require(cluster.get("namespace") == NAMESPACE, "edge namespace must be hamster-system")
    host = public.get("host", "")
    system.require(isinstance(host, str) and len(host) <= 253 and "." in host and
                   all(HOST.fullmatch(label) for label in host.split(".")) and
                   any(c.isalpha() for c in host), "edge needs a DNS hostname")
    for key in ("static_ip_name", "managed_certificate_name"):
        system.require(isinstance(public.get(key), str) and NAME.fullmatch(public[key]),
                       f"edge requires {key}")
    system.require(not public.get("tls_secret"), "bootstrap requires managed certificate without TLS Secret")
    adoption = {"meta.helm.sh/release-name": NAMESPACE, "meta.helm.sh/release-namespace": NAMESPACE}

    def resource(kind: str, name: str, version: str, spec: dict, annotations: dict | None = None) -> dict:
        return {"apiVersion": version, "kind": kind, "metadata": {
            "name": name, "namespace": NAMESPACE,
            "labels": {"app.kubernetes.io/part-of": NAMESPACE, "app.kubernetes.io/managed-by": "Helm"},
            "annotations": {**adoption, **(annotations or {})}}, "spec": spec}

    certificate = resource("ManagedCertificate", public["managed_certificate_name"], "networking.gke.io/v1",
                           {"domains": [host]})
    ingress = resource("Ingress", "adam", "networking.k8s.io/v1", {
        "ingressClassName": "gce", "rules": [{"host": host, "http": {"paths": [{
            "path": "/", "pathType": "Prefix", "backend": {"service": {
                "name": "adam", "port": {"name": "http"}}}}]}}]}, {
        "kubernetes.io/ingress.class": "gce",
        "networking.gke.io/managed-certificates": public["managed_certificate_name"],
        "kubernetes.io/ingress.global-static-ip-name": public["static_ip_name"]})
    backend = resource("BackendConfig", "adam-health", "cloud.google.com/v1", {
        "timeoutSec": 3600, "healthCheck": {"type": "HTTP", "requestPath": "/", "port": 3000}})
    service = resource("Service", "adam", "v1", {
        "type": "ClusterIP", "selector": {"hamster.system/adam-edge-bootstrap": "closed"},
        "ports": [{"name": "http", "port": 3000, "targetPort": "http", "protocol": "TCP"}]},
        {"cloud.google.com/neg": '{"ingress": true}',
         "cloud.google.com/backend-config": '{"default": "adam-health"}'})
    return {"apiVersion": "v1", "kind": "List", "items": [certificate, ingress, backend, service]}


def identical_bootstrap(existing: dict, desired: dict) -> bool:
    if existing.get("apiVersion") != desired["apiVersion"] or existing.get("kind") != desired["kind"]:
        return False
    metadata = existing.get("metadata", {})
    if not isinstance(metadata, dict) or not isinstance(existing.get("spec"), dict): return False
    if any(not isinstance(metadata.get(group), dict) for group in ("labels", "annotations")): return False
    for key in ("name", "namespace"):
        if metadata.get(key) != desired["metadata"][key]: return False
    for group in ("labels", "annotations"):
        for key, value in desired["metadata"][group].items():
            if metadata.get(group, {}).get(key) != value: return False
    spec = copy.deepcopy(existing.get("spec", {}))
    if desired["kind"] == "Service":
        for key, default in (("sessionAffinity", "None"), ("internalTrafficPolicy", "Cluster"),
                             ("ipFamilyPolicy", "SingleStack"), ("ipFamilies", ["IPv4"])):
            if key in spec and spec.pop(key) != default: return False
        for key in ("clusterIP", "clusterIPs"):
            if key in spec:
                addresses = spec.pop(key)
                if isinstance(addresses, str): addresses = [addresses]
                if not isinstance(addresses, list) or len(addresses) != 1: return False
                try:
                    if ipaddress.ip_address(addresses[0]).version != 4: return False
                except ValueError: return False
    return spec == desired["spec"]


def command(args: list[str], payload: str | None = None) -> str:
    result = subprocess.run(args, input=payload, capture_output=True, text=True, timeout=30)
    system.require(result.returncode == 0, "edge Kubernetes command failed; no application changes requested")
    return result.stdout.strip()


def prepare(stack: dict) -> int:
    manifest = render(stack)
    system.check_public_address(stack)
    prefix = ["kubectl", "--context", stack["cluster"]["kube_context"], "-n", NAMESPACE]
    missing = []
    for desired in manifest["items"]:
        identity = f'{desired["kind"].lower()}/{desired["metadata"]["name"]}'
        raw = command([*prefix, "get", identity, "--ignore-not-found", "-o", "json"])
        if not raw:
            missing.append(desired)
            continue
        try: existing = json.loads(raw)
        except json.JSONDecodeError as error:
            raise system.InvalidConfiguration("edge resource response is invalid JSON") from error
        system.require(isinstance(existing, dict) and identical_bootstrap(existing, desired),
                       "existing edge resource is unowned or differs from the closed bootstrap; refusing changes")
    if missing:
        # Create, never upsert: a racing live Service cannot be overwritten.
        command([*prefix, "create", "-f", "-"], json.dumps({**manifest, "items": missing}))
    return len(missing)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=("render", "prepare"), default="render")
    parser.add_argument("--stack", required=True, type=Path)
    args = parser.parse_args()
    try:
        stack = system.read_json(args.stack)
        if args.action == "render": print(json.dumps(render(stack), indent=2))
        else: print(f"Closed certificate edge prepared: {prepare(stack)} missing resources created; no applications installed")
        return 0
    except (system.InvalidConfiguration, OSError, ValueError, KeyError, TypeError,
            subprocess.SubprocessError) as error:
        print(f"adam-edge: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__": raise SystemExit(main())
