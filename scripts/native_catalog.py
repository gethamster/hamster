"""Retire obsolete publisher processes while preserving native runtime ownership."""
import copy
import json
from pathlib import PurePosixPath


REMOVED_BINARIES = {"system-worker", "system-admission"}
REMOVED_FILES = {"config/registry-admission.json", "config/registry-admission-token",
                 "config/preview-pipeline.json"}


def retire_publishers(catalog):
    result = copy.deepcopy(catalog)
    services = result.get("profile", {}).get("services", {})
    retired = {name for name, service in services.items()
               if (service.get("artifact") == "system-helper" and name in {"admission", "registry-admission"})
               or any(PurePosixPath(service.get(key, "")).name in REMOVED_BINARIES
                      for key in ("executable", "runtimeExecutable"))}
    for name in retired:
        del services[name]
    result["order"] = [name for name in result.get("order", []) if name not in retired]
    result["readiness"] = {name: value for name, value in result.get("readiness", {}).items()
                           if name not in retired}
    result["initialise"] = [item for item in result.get("initialise", [])
                            if item.get("service") not in retired
                            and PurePosixPath(item.get("executable", "")).name not in REMOVED_BINARIES]
    result["files"] = [item for item in result.get("files", []) if item.get("path") not in REMOVED_FILES]
    result.pop("previewPipeline", None)
    for service in services.values():
        if isinstance(service.get("dependsOn"), list):
            service["dependsOn"] = [name for name in service["dependsOn"] if name not in retired]
    if any(name in json.dumps(result) for name in REMOVED_BINARIES):
        raise ValueError("retired publisher reference remains in native catalog")
    return result
