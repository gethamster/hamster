#!/usr/bin/env python3
"""Exercise a frozen signed Mac release through its owning installation CLI.

This command consumes prebuilt artifacts. It never publishes qualification,
changes release policy, or imports another installation's credentials.
"""
import argparse
import base64
import hashlib
import http.cookiejar
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import secrets
import shutil
import signal
import socket
import stat
import subprocess
import tarfile
import tempfile
from urllib.parse import urlsplit
import urllib.error
import urllib.request

TARGET = "local-darwin-arm64"
CHECKS = ["artifact-integrity", "installed-configuration", "service-health",
          "reconciliation", "feature-defaults"]
ROOT = Path(__file__).resolve().parents[1]
TRUST_KEY = ROOT / "distribution/native/release-public-key.pem"
GIB = 1024 ** 3
DIAGNOSTICS = None


class Held(ValueError):
    """An input or runtime prerequisite is unavailable."""


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique(pairs):
    value = {}
    for key, item in pairs:
        require(key not in value, "duplicate JSON field")
        value[key] = item
    return value


def decode(data):
    return json.loads(data, object_pairs_hook=unique,
                      parse_constant=lambda _: (_ for _ in ()).throw(ValueError("nonfinite JSON")))


def read(path, limit=4 * 1024 ** 2, private=False):
    if not path.exists() and not path.is_symlink():
        raise Held("required input is unavailable")
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_size <= limit, "input must be a bounded regular file")
    if private:
        require(info.st_uid == os.geteuid() and info.st_mode & 0o077 == 0
                and info.st_nlink == 1, "private input must be owned and mode 0600")
    return path.read_bytes()


def digest(path):
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 ** 2), b""):
            value.update(block)
    return value.hexdigest()


def encoded(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
                      allow_nan=False).encode()


def envelope(path, public_key):
    value = decode(read(path))
    require(set(value) == {"schema_version", "key_id", "payload", "signature"}
            and value["schema_version"] == 1, "signed envelope required")
    data = base64.b64decode(value["payload"], validate=True)
    signature = base64.b64decode(value["signature"], validate=True)
    require(len(data) <= 2 * 1024 ** 2 and 8 <= len(signature) <= 80, "signed payload exceeds bounds")
    with tempfile.TemporaryDirectory(prefix="native-smoke-signature-") as directory:
        payload, sig = Path(directory) / "payload", Path(directory) / "signature"
        payload.write_bytes(data)
        sig.write_bytes(signature)
        result = subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(public_key),
                                 "-signature", str(sig), str(payload)], capture_output=True)
        require(result.returncode == 0, "release signature verification failed")
    return decode(data)


def asset_path(mirror, uri):
    parsed = urlsplit(uri)
    parts = parsed.path.split("/")
    github = (parsed.netloc == "github.com" and len(parts) == 7
              and parts[1] == "gethamster" and parts[2] in {"system", "oss-system"}
              and parts[3:5] == ["releases", "download"])
    r2 = parsed.netloc == "dl.tryhamster.dev" and len(parts) == 4 and parts[1] == "releases"
    require(parsed.scheme == "https" and not parsed.query and not parsed.fragment
            and (github or r2), "unsupported native mirror URI")
    release_path = parts[-2:]
    require(all(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", item)
                and item not in {".", ".."} for item in release_path), "invalid native asset path")
    path = mirror.joinpath(*release_path)
    require(path.resolve().is_relative_to(mirror.resolve())
            and not any(parent.is_symlink() for parent in [path, *path.parents]
                        if parent != mirror.parent), "mirror assets cannot traverse links")
    return path


def checked_asset(mirror, pin):
    path = asset_path(mirror, pin["uri"])
    if not path.exists():
        raise Held("frozen release mirror is missing a required artifact")
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and type(pin["bytes"]) is int
            and info.st_size == pin["bytes"] and digest(path) == pin["sha256"],
            "artifact bytes differ from signed pin")
    return path


def verify(args):
    require(read(args.public_key) == read(TRUST_KEY), "public key differs from the compiled release authority")
    manifest = envelope(args.manifest, args.public_key)
    require(manifest.get("schema_version") == 1, "unsupported root manifest")
    entry = manifest["tracks"][args.track]
    entry_digest = hashlib.sha256(encoded(entry)).hexdigest()
    require(entry_digest == args.entry_digest, "frozen track entry differs")
    if TARGET not in entry["targets"]:
        raise Held("selected track has no Mac target")
    target = entry["targets"][TARGET]
    native_path = checked_asset(args.mirror, target["manifest"])
    native = envelope(native_path, args.public_key)
    require(native.get("schema_version") == 1 and native.get("platform") == "darwin-arm64",
            "signed Mac native target required")
    catalog_path = checked_asset(args.mirror, native["catalog"])
    catalog = decode(read(catalog_path))
    spec = importlib.util.spec_from_file_location("native_smoke_catalog", ROOT / "scripts/portable-native-release.py")
    producer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(producer)
    producer.validate_catalog(catalog)
    names = set(target["components"])
    require(names == set(native["artifacts"]) == set(catalog["profile"]["artifacts"]),
            "target must retain its complete component set")
    archives = {}
    for name in sorted(names):
        component, selected = entry["components"][name], native["artifacts"][name]
        expected = component["artifacts"][TARGET]
        require(selected["version"] == component["version"]
                and selected["source_commit"] == component["source_commit"]
                and all(selected[key] == expected[key] for key in ["uri", "sha256", "bytes"]),
                "native component differs from frozen root")
        archive = checked_asset(args.mirror, selected)
        pin = catalog["profile"]["artifacts"][name]
        require(pin["sourceCommit"] == selected["source_commit"]
                and pin["sha256"] == selected["sha256"] and pin["bytes"] == selected["bytes"],
                "catalog component differs from frozen native target")
        # Directory installs read every archive beside their catalog, even reused releases.
        installed_source = catalog_path.parent / pin["archive"]
        require(installed_source.is_file() and not installed_source.is_symlink()
                and installed_source.stat().st_size == selected["bytes"]
                and digest(installed_source) == selected["sha256"], "install directory is missing an exact reused archive")
        archives[name] = archive
    require(args.manifest.resolve() == (args.mirror / "tracks.json").resolve(),
            "mirror tracks.json must be the frozen signed root")
    execution = catalog["applications"]["manifest"]["applications"]["agent"]["local"]["execution"]
    if execution.get("profile") != "local" or execution.get("sandboxBackend") != "process":
        raise Held("this runner cannot qualify the selected execution backend")
    if execution.get("modelProvider") != "chatgpt":
        raise Held("an explicit provider input adapter is required")
    return entry, native, catalog, catalog_path, archives


def resources(archives, directory):
    compressed = sum(path.stat().st_size for path in archives.values())
    expanded = 0
    for path in archives.values():
        count, total = 0, 0
        with tarfile.open(path, "r:gz") as archive:
            for member in archive:
                count += 1
                total += member.size
                require(count <= 200000 and total <= 4 * GIB, "archive exceeds native extraction budget")
        expanded += total
    needed = 2 * compressed + 2 * expanded + GIB
    memory = int(subprocess.check_output(["sysctl", "-n", "hw.memsize"]))
    free = shutil.disk_usage(directory).free
    if memory < 7 * GIB or free < needed:
        raise Held("runner lacks measured memory or disk headroom for the complete installation")
    return {"compressed_bytes": compressed, "expanded_bytes": expanded,
            "required_free_bytes": needed, "free_bytes": free, "physical_memory_bytes": memory}


def helper(archive, destination):
    required = {"bin/system"}
    allowed = required | {"LICENSE"}
    seen = set()
    with tarfile.open(archive, "r:gz") as source:
        for member in source:
            if member.isdir():
                require(member.name in {"bin", "bin/"}, "unexpected helper directory")
                continue
            require(member.isfile() and member.name in allowed and member.name not in seen
                    and not member.mode & 0o7000 and member.size <= 256 * 1024 ** 2,
                    "invalid helper archive member")
            seen.add(member.name)
            target = destination / member.name
            target.parent.mkdir(parents=True, exist_ok=True)
            with source.extractfile(member) as original, target.open("xb") as output:
                shutil.copyfileobj(original, output)
            if member.name in required:
                header = target.read_bytes()[:8]
                require(header == b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01", "helper is not ARM64 Mach-O")
                target.chmod(0o700)
            else:
                target.chmod(0o600)
    require(required <= seen, "helper archive must contain bin/system")
    return destination / "bin/system"


def run(command, *, output=False):
    environment = {key: os.environ[key] for key in ["PATH", "HOME", "TMPDIR"] if key in os.environ}
    value = subprocess.run([str(item) for item in command], env=environment,
                           capture_output=True, timeout=900)
    if DIAGNOSTICS is not None:
        for name, data in [("stdout", value.stdout), ("stderr", value.stderr)]:
            path = DIAGNOSTICS / (str(len(list(DIAGNOSTICS.iterdir()))) + "-" + name)
            with path.open("xb") as log:
                log.write(data)
            path.chmod(0o600)
    require(value.returncode == 0, "native CLI operation failed: " + str(command[1]))
    if output:
        require(len(value.stdout) <= 4 * 1024 ** 2, "native CLI output exceeds bound")
        return decode(value.stdout)


def configuration(path, destination, access_file=None):
    values = ({"SYSTEM_AGENT_CHATGPT_ACCESS_FILE": str(access_file)} if access_file is not None
              else decode(read(path, 65536, private=True)) if path is not None else {})
    require(isinstance(values, dict) and all(isinstance(k, str) and isinstance(v, str)
                                            for k, v in values.items()), "private owner settings must be strings")
    allowed = {"SYSTEM_AGENT_CHATGPT_ACCESS_FILE", "SYSTEM_CONFIG_INPUT_ONLY"}
    require(set(values).issubset(allowed), "smoke owner input cannot change the selected execution profile")
    owner = values.get("SYSTEM_AGENT_CHATGPT_ACCESS_FILE")
    if owner:
        read(Path(owner), 1024 ** 2, private=True)
    values["SYSTEM_CONFIG_INPUT_ONLY"] = "1"
    destination.write_bytes(encoded(values))
    destination.chmod(0o600)
    return destination


def validate_status(value, entry, native, track, entry_digest):
    require(value.get("track") == track and value.get("manifest_digest") == entry_digest
            and value.get("feature_flags") == entry["feature_flags"]
            and value.get("pins") == {} and not value.get("recovery_required")
            and not value.get("quiesced"), "installed track configuration differs")
    current = value.get("current", {})
    require(current.get("track") == track and current.get("manifest_digest") == entry_digest
            and current.get("catalog_sha256") == native["catalog"]["sha256"]
            and current.get("artifacts") == {name: item["version"] for name, item in native["artifacts"].items()},
            "installed versions differ from frozen target")
    require(value.get("health", {}).get("healthy") is True, "complete native service health failed")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, response, code, message, headers, location):
        return None


def request_json(client, origin, path, body=None):
    headers = {"Origin": origin, "Content-Type": "application/json"}
    request = urllib.request.Request(origin + path, data=None if body is None else encoded(body), headers=headers)
    try:
        with client.open(request, timeout=30) as response:
            data = response.read(1024 ** 2 + 1)
            require(response.status == 200 and len(data) <= 1024 ** 2, "local identity response differs")
    except urllib.error.HTTPError as error:
        raise ValueError("local identity request failed: HTTP " + str(error.code)) from None
    return decode(data)


def owner_session(state, studio_port):
    origin = "http://127.0.0.1:" + str(studio_port)
    backend = decode(read(state / "config/studio-identity/backend.json", private=True))
    require(backend.get("STUDIO_PUBLIC_ORIGIN") == origin, "identity redirects differ from the installed Studio origin")
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect(),
                                        urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
    config = request_json(client, origin, "/auth/config")
    require(config.get("setupAvailable") is True and config.get("setupTokenRequired") is True
            and isinstance(config.get("loginToken"), str), "fresh local identity setup unavailable")
    setup = read(state / "config/studio-identity/setup-token", private=True).decode().strip()
    require(setup and not any(character.isspace() for character in setup), "invalid local identity setup capability")
    request_json(client, origin, "/auth/signup", {
        "email": "native-smoke-" + secrets.token_hex(12) + "@example.test",
        "name": "Native release smoke", "password": "Aa1!" + secrets.token_urlsafe(36),
        "loginToken": config["loginToken"], "setupToken": setup,
    })
    return client, origin


def check_features(client, origin, entry, track, entry_digest):
    value = request_json(client, origin, "/api/v1/system/features")
    require(value.get("track") == track and value.get("manifest_digest") == entry_digest
            and value.get("flags") == {"studio.release-details": entry["feature_flags"].get("studio.release-details", False)},
            "authenticated client feature defaults differ from installed policy")


def exercise(cli, args, entry, native, catalog_path, config):
    common = ["--scope", "local", "--state-dir", args.state_dir]
    update = [cli, "update", *common, "--release-dir", args.mirror, "--config", config]
    run([cli, "install", "native", *common, "--port-offset", str(args.port_offset),
         "--release-dir", catalog_path.parent, "--track", args.track, "--config", config])
    # The installation owns a live-discovery timer. Freeze this test's source by
    # removing only its timer; exercise the same poll command against the mirror.
    unregister_poller(args.state_dir)
    run([*update, "--apply", "--track", args.track])
    run([*update, "--poll"])
    validate_status(run([*update, "--status"], output=True), entry, native, args.track, args.entry_digest)
    health = run([cli, "status", "native", *common], output=True)
    require(health.get("completeSystem") is True and health.get("ready") is True,
            "full installation health failed")
    services = decode(read(catalog_path))["profile"]["services"]
    expected_services = set(services)
    require(set(health.get("services", {})) == expected_services
            and all(item.get("ready") is True for item in health["services"].values()),
            "installed service membership or readiness differs")
    client, origin = owner_session(args.state_dir, services["studio"]["ports"]["http"] + args.port_offset)
    check_features(client, origin, entry, args.track, args.entry_digest)
    run([cli, "stop", "native", *common])
    stopped = run([cli, "status", "native", *common], output=True)
    require(all(item.get("running") is False for item in stopped["services"].values()), "native stop left services running")
    run([cli, "start", "native", *common])
    unregister_poller(args.state_dir)
    # Each invocation is a fresh process. No Studio page or browser drives reconciliation.
    run([*update, "--poll"])
    validate_status(run([*update, "--status"], output=True), entry, native, args.track, args.entry_digest)
    check_features(client, origin, entry, args.track, args.entry_digest)


def unregister_poller(state):
    label = "dev.hamster.system.updates." + hashlib.sha256(os.fsencode(state)).hexdigest()[:16]
    plist = Path.home() / "Library/LaunchAgents" / (label + ".plist")
    if plist.exists():
        data = read(plist)
        require(str(state).encode() in data and label.encode() in data, "updater is not owned by this smoke")
        result = subprocess.run(["launchctl", "bootout", f"gui/{os.geteuid()}/{label}"], capture_output=True)
        if result.returncode:
            absent = subprocess.run(["launchctl", "print", f"gui/{os.geteuid()}/{label}"], capture_output=True)
            require(absent.returncode != 0, "cannot stop the smoke updater")
        plist.unlink()


def cleanup(cli, state, token):
    require((state / ".smoke-owner").read_text() == token, "smoke state ownership changed")
    unregister_poller(state)
    if (state / "installation.json").exists():
        run([cli, "stop", "native", "--scope", "local", "--state-dir", state])
        value = run([cli, "status", "native", "--scope", "local", "--state-dir", state], output=True)
        require(all(not item["running"] for item in value["services"].values()), "smoke processes remain")
    shutil.rmtree(state)


def main():
    global DIAGNOSTICS
    DIAGNOSTICS = None
    def interrupted(_number, _frame):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["manifest", "public-key", "mirror", "state-dir", "output"]:
        parser.add_argument("--" + name, type=Path, required=True)
    owner = parser.add_mutually_exclusive_group()
    owner.add_argument("--config", type=Path)
    owner.add_argument("--chatgpt-access-file", type=Path)
    parser.add_argument("--entry-digest", required=True)
    parser.add_argument("--track", required=True, choices=["general-release", "early-release", "developer-preview"])
    parser.add_argument("--port-offset", type=int, default=10000)
    args = parser.parse_args()
    if not args.output.is_absolute() or args.output.exists() or args.output.is_symlink():
        parser.error("result path must be new and absolute")
    if not args.state_dir.is_absolute():
        parser.error("state directory must be absolute")
    args.state_dir = args.state_dir.parent.resolve(strict=True) / args.state_dir.name
    if args.output.resolve().is_relative_to(args.state_dir):
        parser.error("result must be outside disposable state")
    result = {"schema_version": 1, "entry_digest": args.entry_digest, "track": args.track,
              "target": TARGET, "status": "held", "checks": []}
    state_created = False
    cli = None
    tools = None
    token = os.urandom(24).hex()
    try:
        if platform.system() != "Darwin" or platform.machine() != "arm64":
            raise Held("native Mac ARM64 runner required")
        require(args.state_dir.is_absolute() and not args.state_dir.exists()
                and not args.state_dir.is_symlink(), "smoke needs a new absolute state directory")
        args.mirror = args.mirror.resolve(strict=True)
        entry, native, catalog, catalog_path, archives = verify(args)
        result["resources"] = resources(archives, args.state_dir.parent)
        ports = [port + args.port_offset for service in catalog["profile"]["services"].values()
                 for port in service["ports"].values()]
        require(len(ports) == len(set(ports)), "catalog contains overlapping listener ports")
        for service in catalog["profile"]["services"].values():
            for port in service["ports"].values():
                require(1024 <= port + args.port_offset <= 65535, "isolated port offset is invalid")
                try:
                    with socket.socket() as probe:
                        probe.bind(("127.0.0.1", port + args.port_offset))
                except OSError as error:
                    raise Held("isolated listener range is unavailable") from error
        tools = Path(tempfile.mkdtemp(prefix="native-smoke-tools-", dir=args.state_dir.parent))
        cli = helper(archives["system-helper"], tools)
        require(subprocess.check_output([str(cli), "--version"], text=True).strip()
                == "system " + entry["components"]["system-helper"]["version"], "helper version differs")
        payload = tools / "tracks-payload.json"
        payload.write_bytes(encoded(envelope(args.manifest, args.public_key)))
        run([cli, "tracks", "validate", payload])
        config = configuration(args.config, tools / "owner.json", args.chatgpt_access_file)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        DIAGNOSTICS = Path(tempfile.mkdtemp(prefix="native-smoke-private-", dir=args.output.parent))
        args.state_dir.mkdir(mode=0o700)
        (args.state_dir / ".smoke-owner").write_text(token)
        (args.state_dir / ".smoke-owner").chmod(0o600)
        state_created = True
        try:
            exercise(cli, args, entry, native, catalog_path, config)
            result.update(status="passed", checks=CHECKS)
        finally:
            cleanup(cli, args.state_dir, token)
            state_created = False
    except Held as error:
        result.update(status="held", reason=str(error))
    except KeyboardInterrupt:
        result.update(status="failed", reason="interrupted")
    except Exception as error:
        # Command output and private configuration never enter the portable result.
        result.update(status="failed", error_type=type(error).__name__,
                      reason=str(error)[:512] if isinstance(error, ValueError) else "local smoke operation failed")
    if state_created:
        result.update(status="failed", cleanup="owned state retained; cleanup did not complete", retained_tools=str(tools))
    elif tools is not None:
        shutil.rmtree(tools)
    if result["status"] != "passed":
        result["checks"] = []
        if DIAGNOSTICS is not None:
            result["private_diagnostics"] = str(DIAGNOSTICS)
    elif DIAGNOSTICS is not None:
        shutil.rmtree(DIAGNOSTICS)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "wb") as output:
        output.write(encoded(result) + b"\n")
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
