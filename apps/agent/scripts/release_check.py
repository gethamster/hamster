#!/usr/bin/env python3
"""Gate native release identity; publish only qualified, immutable asset names."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tarfile
import tempfile
import tomllib

sys.dont_write_bytecode = True
REPOSITORY = "gethamster/system"
SDK_REPOSITORY = "https://github.com/gethamster/adam.git"
SDK_VERSION = "0.1.29"
TARGETS = {"aarch64-apple-darwin": ("Darwin", "arm64"),
           "x86_64-unknown-linux-gnu": ("Linux", "x86_64")}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def command(args, cwd=None):
    env = dict(os.environ)
    env.pop("SDK_READ_TOKEN", None)
    result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    require(result.returncode == 0, "Command failed: " + args[0])
    return result.stdout.strip()


@contextmanager
def sdk_environment():
    token = os.environ.get("SDK_READ_TOKEN", "")
    require(token and token.strip() == token and "\n" not in token,
            "Private Adam CI read credential is required; confirm the existing secret name")
    with tempfile.TemporaryDirectory(prefix="adam-ci-auth-") as temporary:
        helper = Path(temporary) / "credential.py"
        helper.write_text('''import os, sys
fields = dict(line.rstrip("\\n").split("=", 1) for line in sys.stdin if "=" in line)
if (sys.argv[-1] == "get" and fields.get("protocol") == "https"
        and fields.get("host") == "github.com" and fields.get("path") in ("gethamster/adam.git", "gethamster/oss-adam.git")):
    print("username=x-access-token")
    print("password=" + os.environ["SDK_READ_TOKEN"])
''')
        helper.chmod(0o600)
        env = dict(os.environ)
        # Neither disk config nor URL arguments contain credentials. Git's store/erase calls are no-ops.
        settings = [("http.https://github.com/.extraheader", ""),
                    ("credential.helper", ""), ("credential.useHttpPath", "true"),
                    ("credential.helper", "!" + shlex.quote(sys.executable) + " " + shlex.quote(str(helper)))]
        env.update({"GIT_CONFIG_COUNT": str(len(settings)), "GIT_TERMINAL_PROMPT": "0",
                    "GIT_ASKPASS": "true", "CARGO_NET_GIT_FETCH_WITH_CLI": "true"})
        for index, (key, value) in enumerate(settings):
            env[f"GIT_CONFIG_KEY_{index}"] = key
            env[f"GIT_CONFIG_VALUE_{index}"] = value
        env.pop("GH_TOKEN", None)
        env.pop("GITHUB_TOKEN", None)
        yield env


def fetch_dependencies(root):
    with sdk_environment() as env:
        result = subprocess.run(["cargo", "fetch", "--locked"], cwd=root, env=env,
                                capture_output=True, text=True)
    require(result.returncode == 0, "Private dependency prefetch failed; check CI read access and locked SDK")
    print("Canonical locked dependencies prefetched; no build ran with the SDK credential.")


def credential_self_test():
    previous = os.environ.get("SDK_READ_TOKEN")
    fixture = "synthetic-ci-read-fixture"
    os.environ["SDK_READ_TOKEN"] = fixture
    try:
        with sdk_environment() as env:
            helper = env["GIT_CONFIG_VALUE_3"]
            assert fixture not in helper and "GH_TOKEN" not in env and "GITHUB_TOKEN" not in env
            for protocol, host, path, accepted in [("https", "github.com", "gethamster/adam.git", True),
                                                    ("https", "github.com", "gethamster/oss-adam.git", True),
                                                    ("https", "github.com", "gethamster/system-agent.git", False),
                                                    ("https", "example.invalid", "gethamster/adam.git", False),
                                                    ("http", "github.com", "gethamster/adam.git", False)]:
                request = f"protocol={protocol}\nhost={host}\npath={path}\n\n"
                result = subprocess.run(["git", "credential", "fill"], input=request, env=env,
                                        capture_output=True, text=True)
                assert (fixture in result.stdout) is accepted
                assert fixture not in result.stderr
            helper_path = Path(shlex.split(helper[1:])[1])
            assert fixture not in helper_path.read_text()
        assert not helper_path.exists()
        import native_package
        assert not any(name in native_package.clean_environment()
                       for name in ("SDK_READ_TOKEN", "GH_TOKEN", "GIT_CONFIG_COUNT", "CARGO_NET_GIT_FETCH_WITH_CLI"))
        os.environ.pop("SDK_READ_TOKEN", None)
        try:
            with sdk_environment():
                raise AssertionError("Missing CI credential admitted")
        except ValueError:
            pass
    finally:
        if previous is None:
            os.environ.pop("SDK_READ_TOKEN", None)
        else:
            os.environ["SDK_READ_TOKEN"] = previous


def token_isolation_self_test():
    from unittest.mock import patch
    result = subprocess.CompletedProcess([], 0, stdout="{}", stderr="")
    with patch.dict(os.environ, {"SDK_READ_TOKEN": "fixture-sdk-read", "GH_TOKEN": "fixture-app",
                                "GITHUB_TOKEN": "fixture-app-fallback"}):
        with patch("subprocess.run", return_value=result) as run:
            api("releases/tags/v" + SDK_VERSION, repository="gethamster/adam")
            assert run.call_args.kwargs["env"]["GH_TOKEN"] == "fixture-sdk-read"
            assert "SDK_READ_TOKEN" not in run.call_args.kwargs["env"]
            api("releases/tags/v0.1.0")
            assert run.call_args.kwargs["env"]["GH_TOKEN"] == "fixture-app"
            assert "SDK_READ_TOKEN" not in run.call_args.kwargs["env"]
            dispatch(["gh", "release", "edit", "fixture"])
            assert run.call_args.kwargs["env"]["GH_TOKEN"] == "fixture-app"
            assert "SDK_READ_TOKEN" not in run.call_args.kwargs["env"]


def metadata(root, tag):
    manifests = [root / "Cargo.toml", *sorted((root / "extensions").rglob("Cargo.toml"))]
    require(len(manifests) > 1, "Extension manifest missing")
    parsed = [tomllib.loads(path.read_text()) for path in manifests]
    version = parsed[0]["package"]["version"]
    require(re.fullmatch(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", tag)
            and tag == "v" + version, "Stable version tag must match Cargo version")
    require(all(value["package"]["version"] == version for value in parsed),
            "Root and extension versions disagree")
    revisions = []

    def dependencies(value):
        if not isinstance(value, dict):
            return
        for key, child in value.items():
            if key in ("dependencies", "build-dependencies", "dev-dependencies"):
                for name, dependency in child.items():
                    if name.startswith("adam") or (isinstance(dependency, dict)
                                                    and dependency.get("git") == SDK_REPOSITORY):
                        require(isinstance(dependency, dict)
                                and dependency.get("git") == SDK_REPOSITORY
                                and re.fullmatch(r"[0-9a-f]{40}", dependency.get("rev", ""))
                                and not any(k in dependency for k in ("path", "tag", "branch")),
                                "Every Adam dependency must use the exact SDK git revision")
                        revisions.append(dependency["rev"])
            dependencies(child)

    for value in parsed:
        dependencies(value)
    require(revisions and len(set(revisions)) == 1, "Adam manifest pins disagree")
    revision = revisions[0]
    packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    adam = [p for p in packages if p["name"].startswith("adam")]
    expected = f"git+{SDK_REPOSITORY}?rev={revision}#{revision}"
    require(any(p["name"] == "adam" for p in adam)
            and all(p.get("source") == expected and p["version"] == SDK_VERSION for p in adam),
            "Entire resolved Adam SDK must match published v" + SDK_VERSION)
    return {"version": version, "sdkRevision": revision}


def remote_tag(repository, tag):
    arguments = ["git", "ls-remote", "--exit-code", repository,
                 "refs/tags/" + tag, "refs/tags/" + tag + "^{}"]
    if repository == SDK_REPOSITORY:
        with sdk_environment() as env:
            result = subprocess.run(arguments, env=env, capture_output=True, text=True)
        require(result.returncode == 0, "Private SDK tag qualification failed")
        lines = result.stdout.strip().splitlines()
    else:
        lines = command(arguments).splitlines()
    refs = dict(line.split()[::-1] for line in lines)
    return refs.get("refs/tags/" + tag + "^{}", refs.get("refs/tags/" + tag))


def api(path, optional=False, repository=REPOSITORY):
    env = dict(os.environ)
    if repository == "gethamster/adam":
        require(env.get("SDK_READ_TOKEN"), "Private SDK API read credential required")
        env["GH_TOKEN"] = env["SDK_READ_TOKEN"]
        env.pop("GITHUB_TOKEN", None)
    env.pop("SDK_READ_TOKEN", None)
    result = subprocess.run(["gh", "api", "repos/" + repository + "/" + path],
                            env=env, capture_output=True, text=True)
    if optional and result.returncode and "HTTP 404" in result.stderr:
        return None
    require(result.returncode == 0, "GitHub qualification read failed")
    return json.loads(result.stdout)


def check_run(runs, commit):
    eligible = [run for run in runs if run["head_sha"] == commit
                and run["head_branch"] == "main" and run["event"] == "push"]
    require(eligible, "Exact tagged main commit needs a Check push/main run")
    latest = max(eligible, key=lambda run: (run["run_number"], run["run_attempt"]))
    require(latest["status"] == "completed" and latest["conclusion"] == "success",
            "Latest Check push/main run for tagged SHA must succeed")


def source(root, tag, publication=False):
    identity = metadata(root, tag)
    require(not command(["git", "status", "--porcelain"], root), "Release source must be clean")
    commit = command(["git", "rev-parse", "HEAD"], root)
    require(command(["git", "rev-parse", "refs/tags/" + tag + "^{commit}"], root) == commit,
            "Tag must identify the exact checked-out commit")
    command(["git", "merge-base", "--is-ancestor", commit, "origin/main"], root)
    identity["commit"] = commit
    if publication:
        require(os.environ.get("GITHUB_REPOSITORY") == REPOSITORY, "Unexpected release repository")
        require(remote_tag(SDK_REPOSITORY, "v" + SDK_VERSION) == identity["sdkRevision"],
                "SDK pin does not match its actually published tag")
        sdk_release = api("releases/tags/v" + SDK_VERSION, repository="gethamster/adam")
        require(sdk_release["tag_name"] == "v" + SDK_VERSION
                and not sdk_release["draft"] and not sdk_release["prerelease"],
                "The exact SDK release must actually be published")
        require(remote_tag("https://github.com/" + REPOSITORY + ".git", tag) == commit,
                "Remote application tag changed")
        runs = api(f"actions/workflows/check.yml/runs?head_sha={commit}&event=push&branch=main&per_page=100")
        check_run(runs["workflow_runs"], commit)
    return identity


def manifest_gate(manifest, identity, target):
    require(target in TARGETS, "Unsupported native release target")
    require(manifest["application"]["version"] == identity["version"]
            and manifest["source"]["gitCommit"] == identity["commit"]
            and manifest["source"]["dirty"] is False
            and manifest["build"]["profile"] == "release", "Development or mismatched release package")
    require(manifest["source"]["sha256"] == identity["sourceSha256"],
            "Package authored source differs from the qualified tag checkout")
    require(manifest["adamSdk"]["version"] == SDK_VERSION
            and manifest["adamSdk"]["gitRevision"] == identity["sdkRevision"], "Package SDK mismatch")
    require(manifest["platform"] == {"rustTarget": target, "os": TARGETS[target][0],
                                    "architecture": TARGETS[target][1]}, "Package platform mismatch")
    require(manifest["build"]["execution"] == {"profile": "studio", "modelProvider": "chatgpt",
                                               "modelId": "gpt-6.1-sol", "contextWindowTokens": 32768},
            "Package execution profile disagrees with the qualified release recipe")


def package_root(directory):
    roots = [path for path in directory.iterdir() if path.is_dir()]
    require(len(roots) == 1, "Expected exactly one extracted native package")
    return roots[0]


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def assets(root, tag, directory):
    import native_package
    identity = source(root, tag)
    identity["sourceSha256"] = native_package.source_digest(native_package.source_files(root))
    expected_names = set()
    for target in TARGETS:
        base = f"system-agent-{identity['version']}-{target}"
        archive = directory / (base + ".tar.gz")
        checksum = directory / (archive.name + ".sha256")
        public_manifest = directory / (base + ".manifest.json")
        expected_names.update((archive.name, checksum.name, public_manifest.name))
        require(checksum.read_text() == sha(archive) + "  " + archive.name + "\n", "Archive checksum mismatch")
        with tempfile.TemporaryDirectory(prefix="native-release-verify-") as temporary:
            unpack = Path(temporary)
            with tarfile.open(archive) as tar:
                members = tar.getmembers()
                require(len(members) <= 8192 and sum(m.size for m in members) <= 1024 ** 3,
                        "Archive inventory exceeds bound")
                require(all((m.isfile() or m.isdir()) and not Path(m.name).is_absolute()
                            and ".." not in Path(m.name).parts
                            and Path(m.name).parts[0] == base for m in members), "Unsafe archive member")
                tar.extractall(unpack, filter="data")
            package = package_root(unpack)
            manifest = native_package.verify(package)
            manifest_gate(manifest, identity, target)
            require(public_manifest.read_bytes() == (package / "manifest.json").read_bytes(),
                    "Published manifest differs from packaged manifest")
    require({p.name for p in directory.iterdir()} == expected_names, "Unexpected or missing release asset")
    sums = "".join(sha(directory / name) + "  " + name + "\n" for name in sorted(expected_names))
    (directory / "SHA256SUMS").write_text(sums)
    return {p.name: "sha256:" + sha(p) for p in directory.iterdir()}


def release_assets(release, tag, expected, complete=False):
    require(release["tag_name"] == tag and not release["prerelease"], "Existing release identity mismatch")
    remote = release["assets"]
    names = [asset["name"] for asset in remote]
    require(len(set(names)) == len(names) and set(names) <= set(expected), "Unexpected existing release assets")
    require(all(asset["state"] == "uploaded" and asset.get("digest") == expected[asset["name"]]
                for asset in remote), "Existing immutable release asset differs")
    missing = set(expected) - set(names)
    require(not missing or (release["draft"] and not complete),
            "Incomplete release: reuse the original qualified artifacts; never overwrite assets")
    return missing


def dispatch(arguments):
    # A nonzero transport result may already have applied. The caller reads its owning receipt next.
    env = dict(os.environ)
    env.pop("SDK_READ_TOKEN", None)
    subprocess.run(arguments, env=env, capture_output=True, text=True)


def publish(root, tag, directory):
    identity = source(root, tag, publication=True)
    # A retried publish must rebuild the same summary, never append or overwrite an asset.
    summary = directory / "SHA256SUMS"
    if summary.exists():
        summary.unlink()
    expected = assets(root, tag, directory)
    release = api("releases/tags/" + tag, optional=True)
    if release is None:
        dispatch(["gh", "release", "create", tag, "--repo", REPOSITORY, "--verify-tag", "--draft",
                  "--target", identity["commit"], "--title", tag, "--generate-notes"])
        release = api("releases/tags/" + tag)
    missing = release_assets(release, tag, expected)
    if missing:
        dispatch(["gh", "release", "upload", tag, "--repo", REPOSITORY,
                  *[str(directory / name) for name in sorted(missing)]])
    release = api("releases/tags/" + tag)
    release_assets(release, tag, expected, complete=True)
    if release["draft"]:
        source(root, tag, publication=True)
        dispatch(["gh", "release", "edit", tag, "--repo", REPOSITORY, "--draft=false"])
    receipt = api("releases/tags/" + tag)
    release_assets(receipt, tag, expected, complete=True)
    require(not receipt["draft"], "Publication is unconfirmed; reconcile the original release")
    print(json.dumps({"publishedRelease": receipt["html_url"]}))


def self_test():
    credential_self_test()
    token_isolation_self_test()
    revision = "a" * 40
    identity = {"version": "0.1.0", "sdkRevision": revision, "commit": "b" * 40,
                "sourceSha256": "d" * 64}
    with tempfile.TemporaryDirectory(prefix="release-contract-") as temporary:
        root = Path(temporary)
        extension = root / "extensions/shared"
        extension.mkdir(parents=True)
        manifest = '[package]\nname="system-agent"\nversion="0.1.0"\n[dependencies]\nadam={git="' + SDK_REPOSITORY + '",rev="' + revision + '"}\n'
        (root / "Cargo.toml").write_text(manifest)
        (extension / "Cargo.toml").write_text(manifest)
        # Keep the adopted release fixture independent of the gate's version constant.
        lock = '[[package]]\nname="adam"\nversion="0.1.29"\nsource="git+' + SDK_REPOSITORY + '?rev=' + revision + '#' + revision + '"\n'
        (root / "Cargo.lock").write_text(lock)
        assert metadata(root, "v0.1.0")["sdkRevision"] == revision
        def rejected(call):
            try:
                call()
            except (ValueError, subprocess.SubprocessError):
                return
            raise AssertionError("Invalid release was admitted")
        rejected(lambda: metadata(root, "v0.1.1"))
        for path, changed, original in [(extension / "Cargo.toml", manifest.replace('version="0.1.0"', 'version="0.1.1"'), manifest),
                                        (extension / "Cargo.toml", manifest.replace(revision, "c" * 40), manifest),
                                        (root / "Cargo.lock", lock.replace("0.1.29", "0.1.23"), lock),
                                        (root / "Cargo.lock", lock.replace('#' + revision, '#' + "c" * 40), lock)]:
            path.write_text(changed); rejected(lambda: metadata(root, "v0.1.0")); path.write_text(original)
        command(["git", "init", "-q", "-b", "main"], root)
        command(["git", "add", "."], root)
        command(["git", "-c", "user.name=Release fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "release fixture"], root)
        command(["git", "tag", "v0.1.0"], root)
        command(["git", "update-ref", "refs/remotes/origin/main", "HEAD"], root)
        assert source(root, "v0.1.0")["version"] == "0.1.0"
        (root / "unreviewed").write_text("candidate")
        rejected(lambda: source(root, "v0.1.0")); (root / "unreviewed").unlink()
        (root / "later-source").write_text("different reviewed commit")
        command(["git", "add", "."], root)
        command(["git", "-c", "user.name=Release fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "later fixture commit"], root)
        rejected(lambda: source(root, "v0.1.0"))
        command(["git", "update-ref", "refs/remotes/origin/main", "HEAD"], root)
        command(["git", "checkout", "-q", "--detach", "v0.1.0"], root)
        assert source(root, "v0.1.0")["version"] == "0.1.0"
        package = {"application": {"version": "0.1.0"}, "source": {"gitCommit": identity["commit"], "dirty": False, "sha256": identity["sourceSha256"]},
                   "adamSdk": {"version": "0.1.29", "gitRevision": revision},
                   "platform": {"rustTarget": "aarch64-apple-darwin", "os": "Darwin", "architecture": "arm64"},
                   "build": {"profile": "release", "execution": {"profile": "studio", "modelProvider": "chatgpt", "modelId": "gpt-6.1-sol", "contextWindowTokens": 32768}}}
        manifest_gate(package, identity, "aarch64-apple-darwin")
        for parent, key, value in [("source", "dirty", True), ("build", "profile", "dev"),
                                   ("source", "gitCommit", "c" * 40), ("adamSdk", "version", "0.1.23"),
                                   ("source", "sha256", "e" * 64),
                                   ("platform", "rustTarget", "x86_64-apple-darwin")]:
            changed = json.loads(json.dumps(package)); changed[parent][key] = value
            rejected(lambda: manifest_gate(changed, identity, "aarch64-apple-darwin"))
        run = {"head_sha": identity["commit"], "head_branch": "main", "event": "push",
               "run_number": 1, "run_attempt": 1, "status": "completed", "conclusion": "success"}
        check_run([run], identity["commit"])
        rejected(lambda: check_run([run, {**run, "run_number": 2, "conclusion": "failure"}], identity["commit"]))
        rejected(lambda: check_run([run, {**run, "run_attempt": 2, "conclusion": "failure"}], identity["commit"]))
        release = {"tag_name": "v0.1.0", "draft": True, "prerelease": False,
                   "assets": [{"name": "archive", "state": "uploaded", "digest": "sha256:a"}]}
        expected = {"archive": "sha256:a", "manifest": "sha256:b"}
        assert release_assets(release, "v0.1.0", expected) == {"manifest"}
        rejected(lambda: release_assets({**release, "draft": False}, "v0.1.0", expected))
        rejected(lambda: release_assets(release, "v0.1.0", {"archive": "sha256:c"}))
    print("Release contract positive/negative checks passed (no build or publication claimed).")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("source", "manifest", "publish", "fetch-dependencies", "self-test"))
    parser.add_argument("--tag")
    parser.add_argument("--target", choices=TARGETS)
    parser.add_argument("--package", type=Path)
    parser.add_argument("--assets", type=Path)
    parser.add_argument("--publication", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    if args.command == "self-test":
        self_test(); return
    if args.command == "fetch-dependencies":
        fetch_dependencies(root); return
    require(args.tag, "Release tag required")
    if args.command == "publish":
        raise ValueError("Native packages publish through the root System distribution release")
    identity = source(root, args.tag, args.publication)
    if args.command == "manifest":
        require(args.package and args.target, "Package and native target required")
        import native_package
        identity["sourceSha256"] = native_package.source_digest(native_package.source_files(root))
        manifest_gate(native_package.verify(args.package), identity, args.target)
    print(json.dumps(identity))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        print("Release gate failed: " + str(error), file=sys.stderr)
        sys.exit(1)
