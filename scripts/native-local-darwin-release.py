#!/usr/bin/env python3
"""Turn built Mac and Linux helper payloads into a staged System track release.

One work directory holds one release. Its ``release.json`` names the accepted
source commit, the release tag and the changed components; every step reads
that file and writes only below the work directory, except ``tracks`` (the
published list saved as ``distribution/tracks.json``, which is not in Git) and ``stage --execute`` (the GitHub
release and the private artifact bucket). Run the steps in order:

``baseline``  download the current signed Mac and Linux targets of a track
``receipts``  write an owning receipt for each built Mac payload
``assemble``  add the local sandbox overlay when missing, assemble the Mac
              catalog and write its unsigned update metadata
``linux``     archive the Linux helper, add the local sandbox overlay when missing
              and write its unsigned update metadata
``sign``      sign both payloads with the release KMS key and write envelopes
``stage``     print (or, with ``--execute``, perform) the asset uploads
``tracks``    stage the new targets in developer-preview only
``layout``    dry-run the public mirror plan for the staged tracks

Building payloads, qualifying the runtime, promotion past developer-preview
(``publish-tracks.py prepare``) and mirroring to dl.tryhamster.dev stay with
their owning tools. See docs/native-updates.md.
"""
import argparse
import base64
import copy
import gzip
import hashlib
import importlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
from release_signatures import verify_signature

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
PUBLIC_KEY = ROOT / "distribution/native/release-public-key.pem"
GITHUB_REPOSITORY = "gethamster/oss-system"
MAC_TARGET, LINUX_TARGET = "local-darwin-arm64", "local-linux-x86_64"
MAC_PREFIX, LINUX_PREFIX = "system-update-local-darwin-arm64", "system-update-local-linux-x86_64"
MAC_CATALOG, LINUX_CATALOG = "system-native-local-darwin-arm64.json", "system-native-local-linux-x86_64.json"
SANDBOX_COMPONENTS = ("openshell", "local-sandbox-access", "sandbox-images")
COMMIT = re.compile(r"[0-9a-f]{40}\Z")
IDENTIFIER = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9._-]{0,126}[A-Za-z0-9])?\Z")
USER_AGENT = "system-mac-release/1"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


sys.path.insert(0, str(SCRIPTS))
darwin = module("native_local_darwin", SCRIPTS / "native-local-darwin.py")
overlay = module("native_local_darwin_sandbox", SCRIPTS / "native-local-darwin-sandbox.py")
mirror = module("public_mirror", SCRIPTS / "mirror-public-releases.py")
import track_catalog  # noqa: E402


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def read_json(path):
    return json.loads(Path(path).read_bytes())


def sha(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def check_file(path, pin):
    require(path.stat().st_size == pin["bytes"] and sha(path) == pin["sha256"],
            f"{path.name} differs from its signed pin")


def run(command, **kwargs):
    print("+ " + shlex.join(str(part) for part in command), file=sys.stderr)
    return subprocess.run([str(part) for part in command], check=True, **kwargs)


class Release:
    """The work directory and its validated ``release.json``."""

    def __init__(self, work):
        self.work = Path(work).resolve()
        config = read_json(self.work / "release.json")
        self.commit = config["source_commit"]
        self.tag = config["release_tag"]
        require(COMMIT.fullmatch(self.commit) is not None, "source_commit must be a full commit")
        require(IDENTIFIER.fullmatch(self.tag) is not None, "release_tag is not a release identifier")
        self.system_version = config["system_version"]
        self.repository = Path(config.get("repository", ROOT)).resolve()
        self.payloads = Path(config["payloads"]).resolve()
        self.tools = Path(config["tools_dir"]).resolve() if config.get("tools_dir") else None
        self.track = config.get("baseline_track", "general-release")
        self.components = config["components"]
        require(isinstance(self.components, dict) and self.components, "components must name the changed Mac payloads")
        for name, value in self.components.items():
            require(isinstance(value, dict) and set(value) <= {"version", "source_commit", "kind", "release_assets", "uri",
                                                                "repository"},
                    f"component {name} has unknown fields")
            # A component built from another repository (Releases) names its checkout.
            require("repository" not in value or (Path(value["repository"]).is_absolute()
                                                  and Path(value["repository"]).is_dir()),
                    f"component {name} repository must be an existing absolute checkout")
            require(COMMIT.fullmatch(value.get("source_commit", self.commit)) is not None,
                    f"component {name} source_commit must be a full commit")
        self.mac = config.get("mac", {})
        self.linux = config.get("linux")

    def path(self, *parts):
        return self.work.joinpath(*parts)

    def version(self, name):
        return self.components[name].get("version", self.commit)

    def source(self, name):
        return self.components[name].get("source_commit", self.commit)

    def repository_of(self, name):
        return Path(self.components[name].get("repository", self.repository)).resolve()

    def tools_environment(self):
        """The SRE native validator imports its siblings from the tools directory."""
        require(self.tools is not None and self.tools.is_dir(), "tools_dir must name the oss-sre scripts directory")
        return {**os.environ, "PYTHONPATH": os.pathsep.join(filter(None, [str(self.tools), os.environ.get("PYTHONPATH")]))}

    def tools_module(self, name):
        require(self.tools is not None and self.tools.is_dir(), "tools_dir must name the oss-sre scripts directory")
        if str(self.tools) not in sys.path:
            sys.path.insert(0, str(self.tools))
        return importlib.import_module(name)


def signed_payload(raw, public_key=PUBLIC_KEY):
    """Verify a native update envelope against the release key and return its payload."""
    envelope = json.loads(raw)
    require(set(envelope) == {"schema_version", "key_id", "payload", "signature"}, "native envelope is malformed")
    payload, signature = (base64.b64decode(envelope[field], validate=True) for field in ("payload", "signature"))
    verify_signature(payload, signature, public_key)
    return json.loads(payload)


def public_url(uri):
    """The dl.tryhamster.dev copy the CLI reads for a System GitHub release asset."""
    asset = mirror.approved_release_asset(uri)
    require(asset is not None, f"{uri} is not a System release asset")
    return f"{mirror.PUBLIC_ORIGIN}/releases/{asset[0]}/{asset[1]}"


def fetch(uri, destination, pin=None):
    if uri.startswith("gs://"):
        run(["gcloud", "storage", "cp", uri, destination, "--project=" + os.environ["SYSTEM_PROJECT_ID"]])
    else:
        url = uri if uri.startswith(mirror.PUBLIC_ORIGIN + "/") else public_url(uri)
        request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        with urllib.request.urlopen(request, timeout=600) as response, open(destination, "wb") as output:
            shutil.copyfileobj(response, output, 1 << 20)
    if pin is not None:
        check_file(Path(destination), pin)


def selected_track(release):
    path = release.repository / "distribution/tracks.json"
    require(path.is_file(), f"save the published release list as {path} first; see docs/native-updates.md")
    return track_catalog.load(path)["tracks"][release.track]


def baseline(release):
    """Download the selected track's signed Mac and Linux targets with every reused Mac archive."""
    entry = selected_track(release)
    root = release.path("baseline")
    for target, folder in ((MAC_TARGET, "mac"), (LINUX_TARGET, "linux")):
        if target == LINUX_TARGET and release.linux is None:
            continue
        pin = entry["targets"][target]["manifest"]
        directory = root / folder
        directory.mkdir(parents=True, exist_ok=True)
        fetch(pin["uri"], directory / "manifest.json", pin)
        payload = signed_payload((directory / "manifest.json").read_bytes())
        fetch(payload["catalog"]["uri"], directory / "catalog.json", payload["catalog"])
        if target != MAC_TARGET:
            continue
        catalog = read_json(directory / "catalog.json")
        archives = directory / "archives"
        archives.mkdir(exist_ok=True)
        for name, artifact in sorted(payload["artifacts"].items()):
            if name in release.components:
                continue  # Rebuilt from this release's payload.
            entry_in_catalog = catalog["profile"]["artifacts"][name]
            path = archives / entry_in_catalog["archive"]
            if path.is_file() and path.stat().st_size == artifact["bytes"] and sha(path) == artifact["sha256"]:
                continue
            fetch(artifact["uri"], path, artifact)
    print(json.dumps({"baseline": str(root), "track": release.track}))


def receipts(release):
    """Owning build receipts for each changed Mac payload, as native-local-darwin.py expects them."""
    def tree(name, commit):
        return subprocess.check_output(["git", "-C", str(release.repository_of(name)), "rev-parse", commit + "^{tree}"],
                                       text=True).strip()
    written = {}
    for name, component in sorted(release.components.items()):
        payload = release.payloads / name
        receipt = {"schemaVersion": 1, "artifact": name, "sourceCommit": release.source(name),
                   "platform": darwin.PLATFORM, "version": release.version(name), "files": darwin.files(payload)}
        if "release_assets" in component:
            # A qualified upstream release (OpenShell) records its original assets.
            receipt["inputs"] = [{"role": role, "asset": Path(asset).name, "path": str(Path(asset).resolve()),
                                  "sha256": sha(asset), "bytes": Path(asset).stat().st_size}
                                 for role, asset in sorted(component["release_assets"].items())]
        else:
            # A component built from an earlier commit names that commit and its tree.
            receipt["inputs"] = [{"sourceCommit": release.source(name), "sourceTree": tree(name, release.source(name))}]
        path = release.path("receipts", name + ".json")
        write_json(path, receipt)
        written[name] = str(path)
    print(json.dumps({"receipts": written}))


def overrides(release):
    result = {}
    for name in release.components:
        value = {"version": release.version(name)}
        if "kind" in release.components[name]:
            value["kind"] = release.components[name]["kind"]
        if "uri" in release.components[name]:
            value["uri"] = release.components[name]["uri"]
        result[name] = value
    return result


def require_unique_ports(catalog):
    """The installer refuses a catalog in which two services listen on one port; refuse it here first."""
    owners = {}
    for name, service in sorted(catalog["profile"]["services"].items()):
        for port in (service.get("ports") or {}).values():
            require(owners.setdefault(port, name) == name,
                    f"duplicate listening port {port}: {owners[port]} and {name}")


# What each Mac artifact is in System's interface declaration (contracts/interfaces.json).
# The Mac `agent` artifact runs the owner on the host; the agent Studio calls (Chief) is
# the `sandbox-agent` the owner delivers into the team workspace, so on a Mac it is the
# agent-harness provider and the studio-agent-api consumer. It is published as its own
# component, which the track-wide interface check does not read as the agent.
INTERFACE_ROLES = {"studio": "studio", "sandbox-agent": "agent"}
INTERFACES = "contracts/interfaces.json"


def interfaces_at(repository, commit):
    """The interface declaration at COMMIT, or None when the commit predates it (level 1)."""
    present = subprocess.run(["git", "-C", str(repository), "cat-file", "-e", commit + "^{commit}"],
                             capture_output=True)
    require(present.returncode == 0, f"{repository} lacks commit {commit}; fetch it to check interfaces")
    shown = subprocess.run(["git", "-C", str(repository), "show", f"{commit}:{INTERFACES}"],
                           capture_output=True, text=True)
    return json.loads(shown.stdout)["interfaces"] if shown.returncode == 0 else None


def interface_mismatches(declarations):
    """Each consumer whose level is outside its provider's range, named by Mac artifact.

    DECLARATIONS maps an artifact to (commit, interfaces or None). The rules are the
    track-wide check's: a commit before the declaration serves and speaks level 1, and a
    commit whose declaration omits an interface neither serves nor calls it."""
    roles = {INTERFACE_ROLES[name]: (name, commit, declared) for name, (commit, declared) in declarations.items()}
    found = []
    for interface in sorted({name for _, _, declared in roles.values() for name in (declared or {})}):
        providers = {declared[interface]["provider"] for _, _, declared in roles.values()
                     if declared and interface in declared}
        provider = next(iter(providers))
        if len(providers) != 1 or provider not in roles:
            continue
        provider_name, provider_commit, offered = roles[provider]
        serves = {"min": 1, "max": 1} if offered is None else (offered.get(interface) or {}).get("serves")
        for role, (name, commit, spoken) in sorted(roles.items()):
            if role == provider:
                continue
            if spoken is None:
                speaks = 1
            elif role in (spoken.get(interface) or {}).get("consumers", {}):
                speaks = spoken[interface]["consumers"][role]["speaks"]
            else:
                continue
            if serves is not None and serves["min"] <= speaks <= serves["max"]:
                continue
            offer = f"serves {serves['min']} to {serves['max']}" if serves else "does not serve it"
            found.append(f"{name} {commit[:12]} speaks {interface} level {speaks}, "
                         f"{provider_name} {provider_commit[:12]} {offer}")
    return found


def require_compatible_chief(release, previous):
    """Refuse a Mac catalog whose Studio and delivered Chief agent cannot talk to each other.

    Studio and the sandbox agent are published separately. A Studio that moved past the
    levels a stale sandbox agent serves installs cleanly and then answers every Chief
    message with a refused request, so the catalog must not be signed. PREVIOUS is the
    baseline update payload; components this release does not change keep its commits."""
    declarations = {}
    for name in INTERFACE_ROLES:
        if name in release.components:
            commit, repository = release.source(name), release.repository_of(name)
        elif name in previous["artifacts"]:
            commit, repository = previous["artifacts"][name].get("source_commit"), release.repository
        else:
            return  # A catalog without Chief's sandbox agent has nothing to pair.
        require(COMMIT.fullmatch(commit or "") is not None, f"{name} has no source commit to check interfaces")
        declarations[name] = (commit, interfaces_at(repository, commit))
    found = interface_mismatches(declarations)
    require(not found, "Studio and the Mac sandbox agent cannot talk to each other; publish a sandbox agent "
            "that serves this Studio first: " + "; ".join(found))


def assemble(release):
    """Mac catalog assembly with the local sandbox overlay, then unsigned update metadata."""
    base = release.path("baseline", "mac")
    current = read_json(base / "catalog.json")
    require_compatible_chief(release, signed_payload((base / "manifest.json").read_bytes()))
    services = current["profile"]["services"]
    # The overlay adds the sandbox services once and keeps them; it also adds Chief's
    # pieces (sandbox owner, knowledge store, model policy) to a catalog without them.
    needed = [] if {"openshell-gateway", "sandbox-access"} <= set(services) else list(SANDBOX_COMPONENTS)
    missing = [name for name in needed if name not in release.components]
    require(not missing, f"the sandbox overlay needs built payloads for {missing}")
    # Chief's pieces arrive with the Mac sandbox agent; a release of another single
    # component leaves the catalog as it was until that agent is published.
    chief = "sandbox-agent" in current["profile"]["artifacts"] or "sandbox-agent" in release.components
    candidate = overlay.compose(current, chief=chief)
    if 'studio' in release.components and (release.repository / 'packages/dependency-preparation').exists():
        require((release.payloads / 'studio/studio/lib/dependency-preparation/installation.json').is_file(),
                'Candidate Studio payload lacks its preparation installation resources')
        preparation = module('native_preparation_catalog', release.repository / 'scripts/dependency-preparation-package.py')
        preparation.configure_catalog(candidate)
    # The Signals collector joins once this catalog's Signals carries it and its CLI stops it.
    signals = module('native_signals', SCRIPTS / 'native_signals.py')
    def source(name):
        if name in release.components:
            return release.payloads / name
        return base / 'archives' / current['profile']['artifacts'][name]['archive']
    signals.configure_catalog(candidate, signals.ready(source('signals'), source('system-helper')))
    require_unique_ports(candidate)
    inputs_dir = release.path("mac-input")
    write_json(inputs_dir / "candidate.json", candidate)
    tracks = read_json(release.repository / "distribution/tracks.json")
    for entry in tracks["tracks"].values():
        for name in release.components:
            entry["components"][name] = {"version": release.version(name), "source_commit": release.source(name),
                                         "artifacts": {}}
    write_json(inputs_dir / "draft-tracks.json", tracks)
    inputs = {}
    for name, artifact in candidate["profile"]["artifacts"].items():
        if name in release.components:
            inputs[name] = {"payload": str(release.payloads / name),
                            "receipt": str(release.path("receipts", name + ".json")),
                            "repository": str(release.repository_of(name))}
        else:
            inputs[name] = {"archive": str(base / "archives" / artifact["archive"])}
    write_json(inputs_dir / "inputs.json", inputs)
    write_json(inputs_dir / "overrides.json", overrides(release))
    assembled = release.path("mac")
    require(not assembled.exists(), f"{assembled} exists; assembly never overwrites a release")
    run([sys.executable, SCRIPTS / "native-local-darwin.py", "assemble", "--tracks", inputs_dir / "draft-tracks.json",
         "--track", release.track, "--catalog", inputs_dir / "candidate.json",
         "--baseline-catalog", base / "catalog.json", "--inputs", inputs_dir / "inputs.json", "--output", assembled])
    previous = signed_payload((base / "manifest.json").read_bytes())
    command = [sys.executable, SCRIPTS / "portable-native-release.py",
               "--catalog", assembled / MAC_CATALOG, "--scope", "local", "--release-id", release.tag,
               "--generation", release.mac.get("generation", previous["generation"] + 1),
               "--system-version", release.system_version, "--artifacts", assembled,
               "--artifact-overrides", inputs_dir / "overrides.json", "--native-baseline", base / "manifest.json",
               "--public-key", PUBLIC_KEY, "--output", release.path("mac-metadata")]
    if release.mac.get("backward_compatible"):
        command.append("--backward-compatible")
    run(command)
    write_json(release.path("mac-metadata.command.json"), [str(part) for part in command])


def linux(release):
    """Linux x86_64 system helper archive and its unsigned update metadata."""
    require(release.linux is not None, "release.json has no linux section")
    payload = release.payloads / release.linux.get("payload", "linux-system-helper")
    output = release.path("linux")
    require(not output.exists(), f"{output} exists; Linux metadata never overwrites a release")
    output.mkdir(parents=True)
    staged = output / "system-helper.tar.gz"
    with staged.open("xb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as zipped:
        with tarfile.open(fileobj=zipped, mode="w") as bundle:
            for path in sorted(item for item in payload.rglob("*") if item.is_file()):
                info = tarfile.TarInfo(path.relative_to(payload).as_posix())
                info.size, info.mtime = path.stat().st_size, 0
                info.mode = 0o755 if path.stat().st_mode & 0o111 else 0o644
                with path.open("rb") as stream:
                    bundle.addfile(info, stream)
    digest = sha(staged)
    archive = f"system-native-local-linux-x86_64-system-helper-{digest[:16]}.tar.gz"
    staged.rename(output / archive)
    base = release.path("baseline", "linux")
    catalog = read_json(base / "catalog.json")
    version = release.version("system-helper") if "system-helper" in release.components else release.system_version
    overrides_value = {"system-helper": {"version": version}}
    # Like the Mac, the Linux catalog gains local sandbox access once; later releases keep
    # it. Composing again adds only Chief's pieces that a catalog still lacks.
    first = not {"openshell-gateway", "sandbox-access"} <= set(catalog["profile"]["services"])
    catalog = overlay.compose(catalog, "linux-x86_64")
    if first:
        overrides_value.update(linux_sandbox(release, catalog, output))
    catalog["profile"]["artifacts"]["system-helper"] = {
        "archive": archive, "bytes": (output / archive).stat().st_size,
        "platform": {"architecture": "x86_64", "os": "linux"}, "sha256": digest,
        "sourceCommit": release.source("system-helper") if "system-helper" in release.components else release.commit}
    applications = catalog.get("applications", {}).get("manifest")
    if isinstance(applications, dict) and "assets" in applications:
        applications["assets"] = {item["archive"]: {"sha256": item["sha256"], "bytes": item["bytes"]}
                                  for item in catalog["profile"]["artifacts"].values()}
    write_json(output / "catalog-input.json", catalog)
    write_json(output / "overrides.json", overrides_value)
    previous = signed_payload((base / "manifest.json").read_bytes())
    command = [sys.executable, SCRIPTS / "portable-native-release.py",
               "--catalog", output / "catalog-input.json", "--scope", "local", "--platform", "linux-x86_64",
               "--release-id", release.tag + "-linux",
               "--generation", release.linux.get("generation", previous["generation"] + 1),
               "--system-version", release.system_version, "--artifacts", output,
               "--artifact-overrides", output / "overrides.json", "--native-baseline", base / "manifest.json",
               "--public-key", PUBLIC_KEY, "--native-tools-dir", release.tools, "--output", output / "metadata"]
    run(command, env=release.tools_environment())
    write_json(release.path("linux-metadata.command.json"), [str(part) for part in command])


def linux_sandbox(release, catalog, output):
    """Bind the Linux sandbox archives named in ``release.json`` (``linux.sandbox``).

    Each of ``openshell`` (the gateway with its Docker driver), ``local-sandbox-access``
    and ``sandbox-images`` (from ``native-local-sandbox-images.py``) names an
    ``archive`` path, its ``source_commit``, ``version`` and ``kind``.
    """
    sandbox = release.linux.get("sandbox") or {}
    missing = [name for name in SANDBOX_COMPONENTS if name not in sandbox]
    require(not missing, f"the Linux sandbox overlay needs archives for {missing}")
    overrides_value = {}
    for name in SANDBOX_COMPONENTS:
        item = sandbox[name]
        require(set(item) == {"archive", "source_commit", "version", "kind"}, f"linux.sandbox.{name} is incomplete")
        require(COMMIT.fullmatch(item["source_commit"]) is not None, f"linux.sandbox.{name} needs a full source commit")
        require(item["kind"] in ("application", "dependency"), f"linux.sandbox.{name} kind is unknown")
        source = Path(item["archive"]).resolve()
        digest = sha(source)
        archive = f"system-native-local-linux-x86_64-{name}-{digest[:16]}.tar.gz"
        shutil.copyfile(source, output / archive)
        catalog["profile"]["artifacts"][name] = {
            "archive": archive, "bytes": (output / archive).stat().st_size, "sha256": digest,
            "platform": {"architecture": "x86_64", "os": "linux"}, "sourceCommit": item["source_commit"]}
        overrides_value[name] = {"version": item["version"], "kind": item["kind"]}
    return overrides_value


def metadata(release):
    """(name, unsigned payload, command record, signed envelope) for each produced platform."""
    result = [("mac", release.path("mac-metadata", MAC_PREFIX + ".payload.json"),
               release.path("mac-metadata.command.json"), release.path("mac-metadata", MAC_PREFIX + ".json"))]
    if release.linux is not None:
        result.append(("linux", release.path("linux", "metadata", LINUX_PREFIX + ".payload.json"),
                       release.path("linux-metadata.command.json"),
                       release.path("linux", "metadata", LINUX_PREFIX + ".json")))
    return result


def sign(release):
    """KMS-sign the exact payload bytes, then let the producer verify them and write the envelope."""
    signer = release.tools_module("native_release")
    for name, payload, command, _ in metadata(release):
        require(payload.is_file(), f"{payload} is missing; run the {name} step first")
        signature = release.path("signatures", name + ".der")
        if not signature.exists():
            signature.parent.mkdir(parents=True, exist_ok=True)
            signer.sign_detached(payload, PUBLIC_KEY, signature)
        run([*read_json(command), "--signature", signature], env=release.tools_environment() if name == "linux" else None)


def released_objects(release):
    """Files this release adds at its own asset locations, with their destinations."""
    uploads = []
    for name, _, _, envelope in metadata(release):
        require(envelope.is_file(), f"{envelope} is missing; run sign first")
        payload = signed_payload(envelope.read_bytes())
        folder = envelope.parent
        prefix = payload["catalog"]["uri"].rsplit("/", 1)[0] + "/"
        files = [envelope, folder / payload["catalog"]["uri"].rsplit("/", 1)[1]]
        archives = release.path("mac") if name == "mac" else release.path("linux")
        for artifact in payload["artifacts"].values():
            if artifact["uri"].startswith(prefix):
                path = archives / artifact["uri"].rsplit("/", 1)[1]
                check_file(path, artifact)
                files.append(path)
        uploads.append((name, prefix, files))
    return uploads


def stage_plan(tag, commit, uploads, project):
    """Upload commands: one immutable Mac prerelease carrying its assets, and the private Linux prefix.

    GitHub releases are immutable once published, so the Mac assets go in the
    same ``gh release create`` that publishes the release (gh uploads them to a
    draft first); a later ``gh release upload`` is refused.
    """
    plan = []
    for name, prefix, files in uploads:
        if name == "mac":
            require(prefix == f"https://github.com/{GITHUB_REPOSITORY}/releases/download/{tag}/",
                    "Mac assets must belong to this release tag")
            plan.append(["gh", "release", "create", tag, "--repo", GITHUB_REPOSITORY, "--prerelease",
                         "--title", tag, "--notes", f"System source: `{commit}`.", *files])
        else:
            require(prefix.startswith("gs://") and prefix.endswith(f"/releases/{tag}-linux/"),
                    "Linux assets must belong to this release's private prefix")
            plan.append(["gcloud", "storage", "cp", "--no-clobber", *files, prefix, "--project=" + project])
    return plan


def stage(release, execute):
    """Upload the Mac assets to a GitHub prerelease and the Linux assets to the artifact bucket."""
    plan = stage_plan(release.tag, release.commit, released_objects(release), os.environ.get("SYSTEM_PROJECT_ID", ""))
    for command in plan:
        if execute:
            run(command)
        else:
            print(shlex.join(str(part) for part in command))


def pin(artifact):
    """A track pin keeps only location and content, with the operator bucket as a token."""
    uri = re.sub(r"\Ags://[a-z0-9][a-z0-9._-]{1,61}[a-z0-9]/releases/", "gs://${SYSTEM_ARTIFACT_BUCKET}/releases/",
                 artifact["uri"])
    return {"uri": uri, "sha256": artifact["sha256"], "bytes": artifact["bytes"]}


def manifest_pin(payload, name, raw):
    """The signed envelope's track pin; it sits beside the catalog it names."""
    location = payload["catalog"]["uri"].rsplit("/", 1)[0] + "/" + name
    return pin({"uri": location, "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)})


def stage_preview(manifest, mac, mac_manifest, linux=None, linux_manifest=None, digest=None):
    """Return tracks with only developer-preview selecting the new Mac (and Linux) targets.

    Components whose Mac (or Linux) pin is new get that pin; a component with a
    new version replaces its entry. Early and general release are promoted
    later from this exact entry, one track per change.
    """
    result = copy.deepcopy(manifest)
    preview = result["tracks"]["developer-preview"]
    targets = [(MAC_TARGET, mac, mac_manifest)]
    if linux is not None:
        targets.append((LINUX_TARGET, linux, linux_manifest))
    for target, payload, manifest_pin in targets:
        release_prefix = payload["catalog"]["uri"].rsplit("/", 1)[0] + "/"
        for name, artifact in sorted(payload["artifacts"].items()):
            if not artifact["uri"].startswith(release_prefix):
                continue  # Unchanged: keeps the pin already in the track.
            current = preview["components"].get(name)
            identity = {"version": artifact["version"], "source_commit": artifact["source_commit"]}
            if current is None or {field: current.get(field) for field in identity} != identity:
                kept = {key: value for key, value in (current or {}).get("artifacts", {}).items()
                        if key in (MAC_TARGET, LINUX_TARGET)}
                require(current is None or set(current.get("artifacts", {})) <= {MAC_TARGET, LINUX_TARGET},
                        f"{name} changes version while other targets still pin the old one")
                current = {**identity, "artifacts": kept}
                preview["components"][name] = current
            current["artifacts"][target] = pin(artifact)
        preview["targets"][target] = {"components": sorted(payload["artifacts"]), "manifest": manifest_pin}
    preview["generation"] = max(entry["generation"] for entry in manifest["tracks"].values()) + 1
    if digest is not None:
        preview["release_id"] = "system-" + digest(preview)[:24]
    return result


def tracks(release, manifest_path):
    """Stage developer-preview in distribution/tracks.json, validated by the release contracts."""
    contracts = release.tools_module("track_rollout").tracks
    operator = release.tools_module("operator_config")
    staged = {}
    for name, _, _, envelope in metadata(release):
        raw = envelope.read_bytes()
        payload = signed_payload(raw)
        staged[name] = (payload, manifest_pin(payload, envelope.name, raw))
    manifest = read_json(manifest_path)
    result = stage_preview(manifest, *staged["mac"], *(staged.get("linux") or (None, None)), digest=contracts.digest)
    resolved = operator.resolve_catalog(json.loads(json.dumps(result)))
    contracts.validate(resolved)
    preview = resolved["tracks"]["developer-preview"]
    contracts.validate_native(preview, MAC_TARGET, staged["mac"][0])
    if "linux" in staged:
        contracts.validate_native(preview, LINUX_TARGET, staged["linux"][0])
    manifest_path.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
    entry = result["tracks"]["developer-preview"]
    print(json.dumps({"developer-preview": {"release_id": entry["release_id"], "generation": entry["generation"]}}))


def layout(release, manifest_path, check_origin):
    """Dry-run the public mirror for the staged tracks and the staged Mac manifest."""
    catalog = track_catalog.load(manifest_path)
    envelope = release.path("mac-metadata", MAC_PREFIX + ".json")
    raw = envelope.read_bytes()
    payload = signed_payload(raw)
    manifests = {}
    for entry in catalog["tracks"].values():
        uri = entry["targets"].get(MAC_TARGET, {}).get("manifest", {}).get("uri")
        if uri and mirror.approved_release_asset(uri) == (release.tag, MAC_PREFIX + ".json"):
            manifests[uri] = raw
    require(manifests, f"no staged track selects {release.tag}; run tracks first")
    with tempfile.TemporaryDirectory(prefix="system-mac-layout-") as temporary:
        key, install = Path(temporary) / "key.pem", Path(temporary) / "install.sh"
        key.write_bytes(b"")
        install.write_bytes(b"")
        # Unchanged Mac targets in other tracks are already mirrored; plan only staged ones.
        for entry in catalog["tracks"].values():
            uri = entry["targets"].get(MAC_TARGET, {}).get("manifest", {}).get("uri")
            if uri not in manifests:
                entry["targets"].pop(MAC_TARGET, None)
        plan = mirror.release_plan(catalog, b"", b"", key, install, manifests)
    required = [public_url(uri)[len(mirror.PUBLIC_ORIGIN) + 1:] for uri in
                [next(iter(manifests)), payload["catalog"]["uri"]]
                + [artifact["uri"] for artifact in payload["artifacts"].values()
                   if not artifact["uri"].startswith(mirror.PUBLIC_ORIGIN + "/")]]
    missing = [key for key in required if key not in plan]
    require(not missing, f"mirror plan omits objects the CLI reads: {missing}")
    report = {}
    for key in sorted(required):
        state = "planned"
        if check_origin:
            request = urllib.request.Request(f"{mirror.PUBLIC_ORIGIN}/{key}", method="HEAD",
                                             headers={"User-Agent": USER_AGENT})
            try:
                with urllib.request.urlopen(request, timeout=60) as response:
                    state = "live" if int(response.headers.get("Content-Length", -1)) == plan[key]["bytes"] else "differs"
            except urllib.error.HTTPError as error:
                state = "absent" if error.code == 404 else f"http {error.code}"
        report[key] = state
    print(json.dumps(report, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("step", choices=["baseline", "receipts", "assemble", "linux", "sign", "stage", "tracks", "layout"])
    parser.add_argument("--work", type=Path, required=True, help="release work directory holding release.json")
    parser.add_argument("--manifest", type=Path, default=ROOT / "distribution/tracks.json")
    parser.add_argument("--execute", action="store_true", help="stage: perform the uploads instead of printing them")
    parser.add_argument("--check-origin", action="store_true", help="layout: report which objects are already public")
    args = parser.parse_args()
    release = Release(args.work)
    steps = {"baseline": baseline, "receipts": receipts, "assemble": assemble, "linux": linux, "sign": sign,
             "stage": lambda value: stage(value, args.execute),
             "tracks": lambda value: tracks(value, args.manifest.resolve()),
             "layout": lambda value: layout(value, args.manifest.resolve(), args.check_origin)}
    steps[args.step](release)


if __name__ == "__main__":
    main()
