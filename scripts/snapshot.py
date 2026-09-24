#!/usr/bin/env python3
"""Render or create crash-consistent GKE PD snapshots of product PVCs."""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys

CLAIMS = {"adam": "data-adam-0", "adam-runs": "runs-data-adam-0",
          "horde": "data-horde-0", "releases": "data-releases-0",
          "signals": "data-signals-0", "horde-repos": "repos-horde-0"}
SNAPSHOT_CLASS = "hamster-retain-pd"


def manifest(namespace: str, stamp: str) -> dict:
    return {
        "apiVersion": "v1", "kind": "List",
        "items": [{
            "apiVersion": "snapshot.storage.k8s.io/v1", "kind": "VolumeSnapshot",
            "metadata": {"name": f"system-{name}-{stamp}", "namespace": namespace,
                         "labels": {"app.kubernetes.io/part-of": "hamster-system",
                                    "hamster.system/component": name}},
            "spec": {"volumeSnapshotClassName": SNAPSHOT_CLASS,
                     "source": {"persistentVolumeClaimName": claim}},
        } for name, claim in CLAIMS.items()],
    }


def run(*command: str, input_text: str | None = None) -> str:
    result = subprocess.run(command, input=input_text, text=True,
                            stdout=subprocess.PIPE, check=True)
    return result.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stack", required=True, type=Path)
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--confirm-context", default="")
    args = parser.parse_args()
    try:
        stack = json.loads(args.stack.read_text())
        cluster = stack["cluster"]
        context = cluster["kube_context"]
        expected = f'gke_{cluster["gcp_project"]}_{cluster["zone"]}_{cluster["name"]}'
        if context != expected:
            raise ValueError("stack context does not match its explicit GCP target")
        stamp = datetime.now(timezone.utc).strftime("%Y%m%d%H%M%S")
        request = manifest(cluster["namespace"], stamp)
        if not args.apply:
            print(json.dumps(request, indent=2))
            return 0
        if args.confirm_context != context:
            raise ValueError("--confirm-context must match the stack context")
        actual = run("kubectl", "config", "current-context")
        if actual != context:
            raise ValueError("active kubectl context differs from the stack target")
        snapshot_class = json.loads(run("kubectl", "--context", context, "get",
                                        "volumesnapshotclass", SNAPSHOT_CLASS, "-o", "json"))
        if (snapshot_class.get("driver") != "pd.csi.storage.gke.io" or
                snapshot_class.get("deletionPolicy") != "Retain"):
            raise ValueError("snapshot class must use retained GKE Persistent Disk snapshots")
        for claim in CLAIMS.values():
            run("kubectl", "--context", context, "-n", cluster["namespace"],
                "get", "pvc", claim, "-o", "name")
        print(run("kubectl", "--context", context, "apply", "-f", "-",
                  input_text=json.dumps(request)))
        for item in request["items"]:
            run("kubectl", "--context", context, "-n", cluster["namespace"],
                "wait", "--for=jsonpath={.status.readyToUse}=true",
                f'volumesnapshot/{item["metadata"]["name"]}', "--timeout=10m")
        print("All five volume snapshots are ready; retain this manifest with the image lock")
        return 0
    except (OSError, KeyError, ValueError, json.JSONDecodeError, subprocess.CalledProcessError) as error:
        print(f"snapshot: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
