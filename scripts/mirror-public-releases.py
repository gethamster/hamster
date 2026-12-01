#!/usr/bin/env python3
"""Mirror an already-qualified signed release catalog to the public R2 download bucket."""
import argparse
import base64
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request
from datetime import datetime, timezone

sys.path.insert(0, str(Path(__file__).resolve().parent))
import publication_config


PUBLIC_ORIGIN = "https://dl.tryhamster.dev"
RELEASE_ASSET_REPOSITORY = "gethamster/hamster"
# Earlier names of the release repository. GitHub redirects them, and signed
# catalogs still name them.
RETIRED_RELEASE_REPOSITORIES = ("gethamster/oss-system", "gethamster/system")
# The CLI accepts assets of all these repositories (`github_asset` in host_update/model.rs).
APPROVED_RELEASE_REPOSITORIES = {RELEASE_ASSET_REPOSITORY, *RETIRED_RELEASE_REPOSITORIES}
# Targets the portable Mac CLI installs from a signed update manifest.
PORTABLE_TARGET = re.compile(r"(local|standalone)-darwin-arm64\Z")
SHORT_CACHE = "public, max-age=60"
INSTALL_CACHE = "public, max-age=300"
SAFE_FILE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,255}\Z")
SHA256 = re.compile(r"[0-9a-f]{64}\Z")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def require_gcs_read(command):
    """Accept only an object read. A destination under gs:// is a write."""
    require(command[:2] == ["gcloud", "storage"] and command[2] in {"cat", "cp"}, "GCS command is not a read")
    positional = [argument for argument in command[3:] if not argument.startswith("--")]
    if command[2] == "cat":
        require(len(positional) == 1 and positional[0].startswith("gs://"), "GCS cat must name one object")
        return
    require(len(positional) == 2 and positional[0].startswith("gs://") and not positional[1].startswith("gs://"),
            "GCS copy must read into a local file")


def accepted_channel_command():
    return ["gcloud", "storage", "cat", publication_config.artifact_prefix() + "/channels/tracks.json",
            "--project=" + publication_config.project_id()]


def read_accepted_channel():
    command = accepted_channel_command()
    require_gcs_read(command)
    require(command[3].endswith("/channels/tracks.json"), "accepted catalog object is not the signed channel")
    raw = subprocess.check_output(command)
    require(0 < len(raw) <= 2 * 1024 * 1024, "accepted catalog is missing or too large")
    return raw


def artifact_name(uri):
    parsed = urllib.parse.urlparse(uri)
    name = urllib.parse.unquote(parsed.path.rsplit("/", 1)[-1])
    require(SAFE_FILE.fullmatch(name) is not None, "artifact URI has an unsafe filename")
    return name


def checked_artifact(uri, value):
    require(isinstance(value, dict) and set(value) >= {"uri", "sha256", "bytes"},
            "artifact metadata is incomplete")
    require(uri == value["uri"] and isinstance(uri, str)
            and urllib.parse.urlparse(uri).scheme in {"gs", "http", "https"},
            "artifact URI is not a downloadable object")
    require(isinstance(value["bytes"], int) and 0 < value["bytes"] <= 2 * 1024**3,
            "artifact size is invalid")
    require(isinstance(value["sha256"], str) and SHA256.fullmatch(value["sha256"]) is not None,
            "artifact checksum is invalid")
    return artifact_name(uri), value["sha256"], value["bytes"]


def approved_release_asset(uri):
    """Return (tag, name) for a System GitHub release asset, as the CLI relocates it.

    The CLI reads `releases/{tag}/{name}` on the public origin for every asset of
    an approved System release repository (`public_asset` in
    packages/system/src/host_update/portable_source.rs). Other URIs return None.
    """
    asset = github_release_asset(uri) if isinstance(uri, str) else None
    if asset is None or asset[0] not in APPROVED_RELEASE_REPOSITORIES:
        return None
    _, tag, name = asset
    require(SAFE_FILE.fullmatch(tag) is not None and SAFE_FILE.fullmatch(name) is not None,
            "release asset URI has an unsafe tag or filename")
    return tag, name


def portable_manifest(raw):
    """Decode a signed native update envelope already pinned by the signed tracks catalog."""
    try:
        envelope = json.loads(raw)
        require(isinstance(envelope, dict) and set(envelope) == {"schema_version", "key_id", "payload", "signature"}
                and envelope["schema_version"] == 1 and isinstance(envelope["payload"], str),
                "native update envelope is malformed")
        manifest = json.loads(base64.b64decode(envelope["payload"], validate=True))
    except (ValueError, TypeError) as error:
        raise ValueError("native update envelope is malformed") from error
    require(isinstance(manifest, dict) and isinstance(manifest.get("catalog"), dict)
            and isinstance(manifest.get("artifacts"), dict) and isinstance(manifest.get("release_id"), str),
            "native update manifest has no catalog or artifacts")
    return manifest


def portable_sources(target, pin, target_manifests):
    """Yield every object the CLI reads tag-keyed for one signed Mac target.

    That is the update manifest itself, the native catalog it names, and every
    archive it pins. The manifest bytes must match the signed tracks pin; the
    catalog and archives are then bound by the manifest's own digests.
    """
    tag, _ = approved_release_asset(pin["uri"])
    raw = target_manifests.get(pin["uri"])
    require(raw is not None, f"signed {target} manifest bytes are required to mirror its catalog: {pin['uri']}")
    require(len(raw) == pin["bytes"] and hmac.compare_digest(hashlib.sha256(raw).hexdigest(), pin["sha256"]),
            f"{target} manifest bytes differ from the signed tracks pin")
    manifest = portable_manifest(raw)
    require(manifest["release_id"] == tag, f"{target} manifest release differs from its release tag")
    catalog = manifest["catalog"]
    require(approved_release_asset(catalog.get("uri")) is not None
            and approved_release_asset(catalog["uri"])[0] == tag,
            f"{target} catalog must be an asset of release {tag}")
    yield catalog
    for name, value in sorted(manifest["artifacts"].items()):
        require(isinstance(value, dict), f"{target} artifact {name} is malformed")
        uri = value.get("uri")
        if isinstance(uri, str) and uri.startswith(PUBLIC_ORIGIN + "/"):
            continue  # Already served from the public origin.
        require(approved_release_asset(uri) is not None,
                f"{target} artifact {name} is not a System release asset")
        yield value


def release_plan(catalog, payload, signature, public_key, install_script, target_manifests):
    """Return the public object plan without fetching or changing remote state.

    `target_manifests` maps each signed Mac target manifest URI to its exact
    bytes, so the plan can include the catalog and archives that manifest pins.
    """
    require(isinstance(catalog, dict) and isinstance(catalog.get("tracks"), dict)
            and catalog["tracks"], "signed catalog has no tracks")
    objects = {
        "channels/tracks.json": {"body": payload, "cache_control": SHORT_CACHE},
        "channels/tracks.json.sig": {"body": signature, "cache_control": SHORT_CACHE},
        "keys/release-public-key.pem": {"body": public_key.read_bytes(), "cache_control": None},
        "install.sh": {"body": install_script.read_bytes(), "cache_control": INSTALL_CACHE,
                       "content_type": "text/x-shellscript"},
    }
    releases = {}

    def add(key, source, body=None):
        name, digest, size = checked_artifact(source.get("uri"), source)
        existing = releases.get(key)
        if existing is not None:
            require(existing["sha256"] == digest and existing["bytes"] == size,
                    "different artifacts share a public release path")
            return
        releases[key] = {"source_uri": source["uri"], "sha256": digest, "bytes": size}
        if body is not None:
            releases[key]["body"] = body

    def add_tagged(source, body=None):
        # The CLI relocates a System release asset to releases/{tag}/{name}.
        asset = approved_release_asset(source.get("uri"))
        if asset is not None:
            add(f"releases/{asset[0]}/{asset[1]}", source, body)

    for track, entry in catalog["tracks"].items():
        require(isinstance(track, str) and isinstance(entry, dict), "invalid track entry")
        version = entry.get("release_id")
        require(isinstance(version, str) and SAFE_FILE.fullmatch(version) is not None,
                "track release ID is invalid")
        sources = []
        for target_name, target in entry.get("targets", {}).items():
            if isinstance(target, dict) and isinstance(target.get("manifest"), dict):
                pin = target["manifest"]
                sources.append(pin)
                if PORTABLE_TARGET.fullmatch(target_name) and approved_release_asset(pin.get("uri")) is not None:
                    checked_artifact(pin.get("uri"), pin)
                    for source in portable_sources(target_name, pin, target_manifests):
                        add_tagged(source)
                    add_tagged(pin, target_manifests[pin["uri"]])
        for component in entry.get("components", {}).values():
            if isinstance(component, dict):
                sources.extend(component.get("artifacts", {}).values())
        for source in sources:
            # Digest-pinned container images live in the private image registry and
            # are not files the public bootstrap installer can download.
            if isinstance(source.get("uri"), str) and source["uri"].startswith("oci://"):
                continue
            name, _, _ = checked_artifact(source.get("uri"), source)
            add(f"releases/{version}/{name}", source)
            add_tagged(source)
    objects.update(releases)
    for key, object_plan in objects.items():
        if key.endswith(".json"):
            object_plan["content_type"] = "application/json"
    return objects


def verified_envelope(path, public_key):
    envelope = json.loads(path.read_bytes())
    require(set(envelope) == {"schema_version", "key_id", "payload", "signature"},
            "signed catalog envelope is malformed")
    require(envelope["schema_version"] == 1 and isinstance(envelope["payload"], str)
            and isinstance(envelope["signature"], str), "signed catalog envelope is malformed")
    try:
        payload, signature = base64.b64decode(envelope["payload"], validate=True), base64.b64decode(
            envelope["signature"], validate=True)
    except ValueError as error:
        raise ValueError("signed catalog envelope uses invalid base64") from error
    with tempfile.TemporaryDirectory(prefix="supabuild-r2-verify-") as temporary:
        root = Path(temporary)
        payload_path, signature_path = root / "tracks.json", root / "tracks.json.sig"
        payload_path.write_bytes(payload)
        signature_path.write_bytes(signature)
        result = subprocess.run(
            ["openssl", "dgst", "-sha256", "-verify", str(public_key), "-signature",
             str(signature_path), str(payload_path)],
            capture_output=True,
            check=False,
        )
        require(result.returncode == 0, "signed catalog signature does not verify")
    return json.loads(payload), payload, signature


def credentials():
    """Read the R2 writer named by operator settings; it must target the configured bucket."""
    project, name = publication_config.r2_writer_secret()
    destination = publication_config.r2_destination()
    raw = subprocess.check_output(
        ["gcloud", "secrets", "versions", "access", "latest", "--secret", name,
         "--project", project],
        text=True,
    )
    value = json.loads(raw)
    required = {"account_id", "access_key_id", "secret_access_key", "bucket", "endpoint"}
    require(isinstance(value, dict) and set(value) == required
            and all(isinstance(value[name], str) and value[name] for name in required),
            "R2 writer secret has an invalid shape")
    require(all(value[field] == expected for field, expected in destination.items()),
            "R2 writer secret targets an unexpected account or bucket")
    return value


def release_asset_url(uri):
    """Fetch retired repository URLs from the repository that now holds the assets."""
    for retired in RETIRED_RELEASE_REPOSITORIES:
        prefix = f"https://github.com/{retired}/"
        if uri.startswith(prefix):
            return f"https://github.com/{RELEASE_ASSET_REPOSITORY}/" + uri[len(prefix):]
    return uri


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


_no_redirect = urllib.request.build_opener(NoRedirect)
_release_assets = {}
USER_AGENT = "supabuild-release-mirror/1"


def open_request(request, follow=True):
    """Single network seam. Redirects are never followed with credentials attached."""
    if follow:
        return urllib.request.urlopen(request, timeout=120)
    return _no_redirect.open(request, timeout=120)


def github_release_asset(uri):
    """Return (repository, tag, file name) for a GitHub release download URL."""
    parsed = urllib.parse.urlparse(uri)
    parts = parsed.path.strip("/").split("/")
    if parsed.netloc != "github.com" or len(parts) != 6 or parts[2:4] != ["releases", "download"]:
        return None
    return "/".join(parts[:2]), urllib.parse.unquote(parts[4]), urllib.parse.unquote(parts[5])


def github_asset_id(repository, tag, name, token):
    """A private repository's browser download URL rejects tokens, so resolve the API asset."""
    key = (repository, tag)
    if key not in _release_assets:
        request = urllib.request.Request(
            f"https://api.github.com/repos/{repository}/releases/tags/{urllib.parse.quote(tag, safe='')}",
            headers={"Authorization": "Bearer " + token, "Accept": "application/vnd.github+json",
                     "X-GitHub-Api-Version": "2022-11-28", "User-Agent": USER_AGENT})
        with open_request(request) as response:
            release = json.loads(response.read())
        _release_assets[key] = {asset["name"]: asset["id"] for asset in release.get("assets", [])}
    require(name in _release_assets[key], f"release {repository}@{tag} has no asset named {name}")
    return _release_assets[key][name]


def copy_response(response, destination):
    with response, destination.open("wb") as output:
        while block := response.read(1024 * 1024):
            output.write(block)


def download_github_asset(repository, tag, name, destination):
    token = os.environ.get("PUBLIC_MIRROR_GH_TOKEN")
    require(bool(token), "PUBLIC_MIRROR_GH_TOKEN is required to read private release assets")
    asset = github_asset_id(repository, tag, name, token)
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repository}/releases/assets/{asset}",
        headers={"Authorization": "Bearer " + token, "Accept": "application/octet-stream",
                 "X-GitHub-Api-Version": "2022-11-28", "User-Agent": USER_AGENT})
    try:
        copy_response(open_request(request, follow=False), destination)
    except urllib.error.HTTPError as error:
        location = error.headers.get("Location")
        if error.code not in (301, 302, 303, 307, 308) or not location:
            raise
        # The signed storage URL carries its own authorization; GitHub's token must not follow it.
        copy_response(open_request(urllib.request.Request(location, headers={"User-Agent": USER_AGENT})),
                      destination)


def download(uri, destination):
    try:
        if uri.startswith("gs://"):
            command = ["gcloud", "storage", "cp", uri, str(destination),
                       "--project=" + publication_config.project_id()]
            require_gcs_read(command)
            subprocess.run(command, check=True)
            return
        uri = release_asset_url(uri)
        asset = github_release_asset(uri)
        if asset is not None and asset[0] == RELEASE_ASSET_REPOSITORY:
            download_github_asset(*asset, destination)
            return
        copy_response(open_request(urllib.request.Request(uri, headers={"User-Agent": USER_AGENT})), destination)
    except Exception as error:
        raise RuntimeError(f"cannot download {uri}: {type(error).__name__}: {error}") from error


def read_target_manifests(catalog, directory, scratch):
    """Return the exact bytes of every signed Mac target manifest in the catalog.

    With `directory`, each manifest is read from DIR/TAG/NAME, or DIR/NAME when
    only one release is staged (an offline dry run); otherwise it is downloaded. Bytes are checked against the
    signed pin in `release_plan`.
    """
    result = {}
    for entry in catalog["tracks"].values():
        for name, target in (entry.get("targets") or {}).items():
            pin = target.get("manifest") if isinstance(target, dict) else None
            if (not PORTABLE_TARGET.fullmatch(name) or not isinstance(pin, dict)
                    or approved_release_asset(pin.get("uri")) is None or pin["uri"] in result):
                continue
            tag, file_name = approved_release_asset(pin["uri"])
            if directory is not None:
                # Tracks on different releases share a file name; DIR/TAG/NAME disambiguates.
                path = directory / tag / file_name
                if not path.is_file():
                    path = directory / file_name
                require(path.is_file(), f"staged manifest {path} is missing")
            else:
                path = scratch / f"manifest-{len(result)}.json"
                download(pin["uri"], path)
            require(path.stat().st_size <= 2 * 1024 * 1024, "target manifest is too large")
            result[pin["uri"]] = path.read_bytes()
    return result


def verify_file(path, digest, size):
    require(path.stat().st_size == size, "downloaded artifact size differs from the signed catalog")
    actual = hashlib.file_digest(path.open("rb"), "sha256").hexdigest()
    require(hmac.compare_digest(actual, digest), "downloaded artifact checksum differs from the signed catalog")


def signing_key(secret, date, region, service):
    key = ("AWS4" + secret).encode()
    for value in (date, region, service, "aws4_request"):
        key = hmac.new(key, value.encode(), hashlib.sha256).digest()
    return key


def s3_request(config, method, key, body=b"", cache_control=None, if_none_match=False, content_type=None):
    endpoint = urllib.parse.urlparse(config["endpoint"])
    path = (endpoint.path.rstrip("/") + "/" + urllib.parse.quote(config["bucket"], safe="")
            + "/" + urllib.parse.quote(key, safe="/"))
    host = endpoint.netloc
    now = datetime.now(timezone.utc)
    stamp, date = now.strftime("%Y%m%dT%H%M%SZ"), now.strftime("%Y%m%d")
    payload_hash = hashlib.sha256(body).hexdigest()
    headers = {"host": host, "x-amz-content-sha256": payload_hash, "x-amz-date": stamp}
    if method == "PUT":
        # urllib otherwise labels every body application/x-www-form-urlencoded.
        headers["content-type"] = content_type or "application/octet-stream"
    if cache_control:
        headers["cache-control"] = cache_control
    if if_none_match:
        headers["if-none-match"] = "*"
    canonical_headers = "".join(f"{name}:{headers[name]}\n" for name in sorted(headers))
    signed_headers = ";".join(sorted(headers))
    canonical = "\n".join([method, path, "", canonical_headers, signed_headers, payload_hash])
    scope = f"{date}/auto/s3/aws4_request"
    to_sign = "\n".join(["AWS4-HMAC-SHA256", stamp, scope, hashlib.sha256(canonical.encode()).hexdigest()])
    signature = hmac.new(signing_key(config["secret_access_key"], date, "auto", "s3"),
                         to_sign.encode(), hashlib.sha256).hexdigest()
    headers["Authorization"] = (
        "AWS4-HMAC-SHA256 Credential=" + config["access_key_id"] + "/" + scope
        + ", SignedHeaders=" + signed_headers + ", Signature=" + signature
    )
    request = urllib.request.Request(endpoint._replace(path=path).geturl(), data=body or None,
                                     headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code


def publish(config, plan):
    # Archives land before the manifests and catalogs that name them, and the
    # channel pointer lands after every releases/* object it references.
    def order(key):
        if key.startswith("releases/"):
            return 1 if key.endswith(".json") else 0
        return {"channels/tracks.json": 3, "channels/tracks.json.sig": 4}.get(key, 2)
    for key in sorted(plan, key=order):
        object_plan = plan[key]
        immutable = key.startswith("releases/")
        if immutable and s3_request(config, "HEAD", key) == 200:
            continue
        body = object_plan.get("body")
        if body is None:
            with tempfile.TemporaryDirectory(prefix="supabuild-r2-download-") as temporary:
                path = Path(temporary) / "artifact"
                download(object_plan["source_uri"], path)
                verify_file(path, object_plan["sha256"], object_plan["bytes"])
                body = path.read_bytes()
        status = s3_request(config, "PUT", key, body, object_plan.get("cache_control"), immutable,
                            object_plan.get("content_type"))
        if immutable and status == 412:
            continue
        require(200 <= status < 300, f"R2 upload failed for {key}")


def direct_preview_point(previous, current):
    """Only a single already-public service/target point can skip the legacy mirror."""
    if previous.get("schema_version") != current.get("schema_version"):
        return False
    old, new = previous.get("tracks"), current.get("tracks")
    if not isinstance(old, dict) or not isinstance(new, dict) or "developer-preview" not in old:
        return False
    if set(old) != set(new) or any(old[name] != new[name] for name in old if name != "developer-preview"):
        return False
    before, after = old["developer-preview"], new["developer-preview"]
    if before["feature_flags"] != after["feature_flags"]:
        return False
    changed = [name for name in after["components"]
               if before["components"].get(name) != after["components"][name]]
    targets = [name for name in after["targets"] if before["targets"].get(name) != after["targets"][name]]
    if (set(before["components"]) != set(after["components"])
            or set(before["targets"]) != set(after["targets"])
            or len(changed) != 1 or len(targets) != 1):
        return False
    name, target = changed[0], targets[0]
    prior, selected = before["components"][name], after["components"][name]
    if target not in prior["artifacts"] or target not in selected.get("target_revisions", {}):
        return False
    expected = json.loads(json.dumps(prior))
    expected["artifacts"][target] = selected["artifacts"][target]
    expected.setdefault("target_revisions", {})[target] = selected["target_revisions"][target]
    descriptor = after["targets"][target]
    artifact_uri = selected["artifacts"][target]["uri"]
    direct_artifact = artifact_uri.startswith(PUBLIC_ORIGIN + "/releases/components/")
    if target == "kubernetes-linux-x86_64":
        direct_artifact = artifact_uri.startswith("oci://")
    return (expected == selected and descriptor["components"] == before["targets"][target]["components"]
            and name in descriptor["components"]
            and direct_artifact
            and descriptor["manifest"]["uri"].startswith(PUBLIC_ORIGIN + "/releases/"))


def publish_direct_preview(storage, catalog, payload, signature, public_key, directory):
    uri = PUBLIC_ORIGIN + "/channels/tracks.json"
    signature_uri = uri + ".sig"
    current = storage.get(uri)
    signed = storage.get(signature_uri)
    if not current or not signed:
        return False
    if current[0] != payload:
        envelope = directory / "previous-public-envelope.json"
        envelope.write_text(json.dumps({"schema_version": 1, "key_id": "release",
                                        "payload": base64.b64encode(current[0]).decode(),
                                        "signature": base64.b64encode(signed[0]).decode()}))
        previous, _, _ = verified_envelope(envelope, public_key)
        if previous == catalog:
            return True
        if not direct_preview_point(previous, catalog):
            return False
    elif signed[0] == signature:
        return True
    for path, destination, data, prior in (
        (directory / "preview.json", uri, payload, current),
        (directory / "preview.sig", signature_uri, signature, signed),
    ):
        if prior[0] != data:
            path.write_bytes(data)
            storage.put(path, destination, prior[1])
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--envelope", type=Path)
    parser.add_argument("--from-accepted-channel", action="store_true",
                        help="read and verify the signed GCS channel without writing to GCS")
    parser.add_argument("--public-key", type=Path, required=True)
    parser.add_argument("--install-script", type=Path, required=True)
    parser.add_argument("--manifest-dir", type=Path,
                        help="read signed Mac target manifests from DIR/TAG/NAME (or DIR/NAME) instead of downloading them")
    parser.add_argument("--tools-dir", type=Path, help="use the direct point path for R2-native preview updates")
    parser.add_argument("--plan", action="store_true", help="validate and print the object plan without remote writes")
    args = parser.parse_args()
    require(bool(args.envelope) != args.from_accepted_channel, "choose one signed catalog source")
    require(args.public_key.is_file() and args.install_script.is_file(), "mirror inputs are missing")
    with tempfile.TemporaryDirectory(prefix="supabuild-r2-channel-") as temporary:
        envelope = args.envelope
        if args.from_accepted_channel:
            envelope = Path(temporary) / "tracks.json"
            envelope.write_bytes(read_accepted_channel())
        catalog, payload, signature = verified_envelope(envelope, args.public_key)
        if args.tools_dir and not args.plan:
            sys.path.insert(0, str(args.tools_dir.resolve()))
            import r2_release
            if publish_direct_preview(r2_release.Storage(), catalog, payload, signature, args.public_key, Path(temporary)):
                print(json.dumps({"origin": PUBLIC_ORIGIN, "publication": "direct-preview"}))
                return
        manifests = read_target_manifests(catalog, args.manifest_dir, Path(temporary))
    plan = release_plan(catalog, payload, signature, args.public_key, args.install_script, manifests)
    if args.plan:
        print(json.dumps({key: {name: value for name, value in object.items() if name != "body"}
                          for key, object in plan.items()}, sort_keys=True))
        return
    publish(credentials(), plan)
    print(json.dumps({"origin": PUBLIC_ORIGIN, "objects": len(plan)}))


if __name__ == "__main__":
    main()
