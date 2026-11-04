"""Retire obsolete publisher processes and the dropped Discovery/Run composition from native catalogs."""
import copy
import json
from pathlib import PurePosixPath
import re


REMOVED_BINARIES = {"system-worker", "system-admission"}
REMOVED_FILES = {"config/native-admission.json", "config/registry-admission.json", "config/registry-admission-token",
                 "config/preview-pipeline.json", "config/delivery-admin-token"}
# The dropped Discovery/Run composition: Runs, Horde with its setup listener and bridge,
# the Adam conversation host that drove them, and the Codex CLI they put on PATH.
DROPPED_SERVICES = {"bridge", "discovery", "horde", "horde-setup", "runs"}
DROPPED_ARTIFACTS = {"bridge", "codex", "discovery", "horde", "runs"}


def runtime_reference_view(catalog):
    """Exclude known historical hash keys from scanning, without changing evidence."""
    result = copy.deepcopy(catalog)
    images = result.get("applications", {}).get("manifest", {}).get("images", {})
    for image in images.values() if isinstance(images, dict) else []:
        inventory = image.get("keyByteHashesRechecked", {}) if isinstance(image, dict) else {}
        if not isinstance(inventory, dict):
            continue
        for binary in REMOVED_BINARIES:
            path = "/usr/local/bin/" + binary
            value = inventory.get(path)
            if isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value):
                del inventory[path]
    return result



def validate_port_references(catalog):
    """Resolve service-local and cross-service port tokens before publication."""
    profile = catalog.get("profile", {})
    services = profile.get("services", {})

    def check(value, location, scope=None):
        if isinstance(value, dict):
            for key, item in value.items():
                check(item, location + "." + key, scope)
        elif isinstance(value, list):
            for index, item in enumerate(value):
                check(item, f"{location}[{index}]", scope)
        elif isinstance(value, str):
            for reference in re.findall(r"\{port:([^{}]+)\}", value):
                service, separator, port = reference.partition("/")
                if not separator:
                    service, port = scope, reference
                if port not in services.get(service, {}).get("ports", {}):
                    raise ValueError(f"unresolved native port reference {reference} at {location}")

    check({key: value for key, value in catalog.items() if key not in {"profile", "initialise"}}, "catalog")
    check({key: value for key, value in profile.items() if key != "services"}, "profile")
    for name, service in services.items():
        check(service, "profile.services." + name, name)
    for index, item in enumerate(catalog.get("initialise", [])):
        check(item, f"initialise[{index}]", item.get("service"))


def retire_publishers(catalog, drop_composition=True):
    """Helper-only releases pass drop_composition=False: they must keep every existing pin."""
    result = copy.deepcopy(catalog)
    services = result.get("profile", {}).get("services", {})
    dropped_services = DROPPED_SERVICES if drop_composition else set()
    dropped_artifacts = DROPPED_ARTIFACTS if drop_composition else set()
    retired = {name for name, service in services.items()
               if (service.get("artifact") == "system-helper" and name in {"admission", "registry-admission"})
               or name in dropped_services or service.get("artifact") in dropped_artifacts
               or any(PurePosixPath(service.get(key, "")).name in REMOVED_BINARIES
                      for key in ("executable", "runtimeExecutable"))}
    for name in retired:
        del services[name]
    artifacts = result.get("profile", {}).get("artifacts", {})
    for name in dropped_artifacts & set(artifacts):
        del artifacts[name]
    for service in services.values():
        environment = service.get("environment")
        path = environment.get("PATH") if isinstance(environment, dict) else None
        if dropped_artifacts and isinstance(path, str):
            environment["PATH"] = ":".join(
                part for part in re.split(r":(?![^{}]*\})", path)
                if not any("{artifact:" + name + "}" in part for name in dropped_artifacts))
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
    manifest = result.get("applications", {}).get("manifest")
    if drop_composition and isinstance(manifest, dict) and isinstance(manifest.get("assets"), dict):
        manifest["assets"] = {item["archive"]: {"sha256": item["sha256"], "bytes": item["bytes"]}
                              for item in artifacts.values()}
    validate_port_references(result)
    view = json.dumps(runtime_reference_view(result))
    if any(name in view for name in REMOVED_BINARIES):
        raise ValueError("retired publisher reference remains in native catalog")
    if any("{artifact:" + name + "}" in view for name in dropped_artifacts):
        raise ValueError("dropped component reference remains in native catalog")
    return result
