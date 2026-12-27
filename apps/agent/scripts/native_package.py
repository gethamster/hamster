#!/usr/bin/env python3
"""Build, verify and launch System's credential-free native release package."""
import signal
import sys

# A launch records a stop request (SIGTERM) from here on, before the other imports:
# see StopRequest. Only the interpreter's own start is earlier, and a request that
# arrives then is still lost.
_EARLY_STOP = []
if __name__ == "__main__" and sys.argv[1:2] == ["launch"]:
    signal.signal(signal.SIGTERM, lambda _number, _frame: _EARLY_STOP.append(True))

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile

APPLICATION = "system-agent"
REVISION = "bin/system-agent.revision"
VERTEX_MODELS = ("gemini-4-hydrogen", "gemini-4-carbon", "gemini-4-argon")
SOURCE_ROOTS = ("src", "agent", "delivery", "extensions", "evals", "vendor", "sandbox")
SOURCE_FILES = ("Cargo.toml", "Cargo.lock", "build.rs", "LICENSE")
# Reviewed qualification source participates in the same authored identity as
# Rust and native agent sources; this is not a general Python payload allowance.
QUALIFICATION_SOURCE_FILES = frozenset({"evals/fixtures/synthetic_oauth_provider.py"})
# A non-Rust file under src/ is authored source only when Rust under src/ compiles it in
# by literal path, relative to the Rust file or to the Cargo manifest.
EMBEDDED_SOURCE = re.compile(r'include_str!\(\s*"([^"\\]+)"\s*\)')
MANIFEST_SOURCE = re.compile(
    r'include_str!\(\s*concat!\(\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*,'
    r'\s*"/src/([^"\\]+)"\s*,?\s*\)\s*\)'
)
HASH = re.compile(r"^[0-9a-f]{64}$")
IDENTITY_PREFIX = "shared/identity/"
# The agent kit's thread-writing rules, which the coding session's guide includes
# (build.rs). A checkout reads them from the kit beside the app; a package keeps them here.
KIT_FILE = "shared/agent-kit/thread-writing.md"
KIT_CHECKOUT = "studio/agent-kit/skills/hamster-oss/references/thread-writing.md"
SEAL_SUFFIX = ".seal"


def require(condition, message):
    if not condition:
        raise ValueError(message)


_DIGESTS = {}


def digest(path):
    """SHA-256 of a regular file. One process hashes a file once: verification reads
    the executable and each packaged file several times, and on a small instance the
    repeats were most of a 40 second start. A changed file (size, modification time
    or inode) is read again."""
    require(path.is_file() and not path.is_symlink(), "Expected a regular package file")
    status = path.stat()
    key = (str(path), status.st_ino, status.st_size, status.st_mtime_ns)
    if key not in _DIGESTS:
        with path.open("rb") as stream:
            hasher = hashlib.sha256()
            for chunk in iter(lambda: stream.read(1 << 20), b""):
                hasher.update(chunk)
        _DIGESTS[key] = hasher.hexdigest()
    return _DIGESTS[key]


def unwritable(status):
    """A file or directory this process can never have changed: root owns it, this
    process is not root, and neither its group nor others may write it."""
    return status.st_uid == 0 and os.geteuid() != 0 and not status.st_mode & 0o022


def read_only(path):
    return bool(os.statvfs(path).f_flag & os.ST_RDONLY)


def adopt_seal(root, mounted_read_only=True):
    """Takes the hashes of a sealed package from its manifest instead of reading it again.

    An image build seals the package it installs: it writes the SHA-256 of
    `manifest.json` to `<package>.seal` beside the package directory. The launcher
    accepts the seal when it names this manifest, root owns the seal, the package
    directory, the manifest and every listed file and directory, no group or other
    user may write them, the launcher is not root, and the package is on a file
    system mounted read-only (a container with a read-only root). The agent then
    cannot have changed the package, and the image is pulled by its digest, so the
    launcher does not read the files again. Reading the 150 MB took most of the start
    on an instance with a tenth of a CPU, while the service was away.

    This does not find a file that root or a damaged disk changed after the build;
    the full read did. Every other check runs unchanged, files the manifest does not
    list are still read and refused, and the private application snapshot in the
    state directory is always read. A package with no seal, with a seal for another
    manifest, on a writable file system, or with any part this process could have
    written is read in full, as before. `mounted_read_only=False` is for the image
    build, which checks its own seal before the image is ever mounted read-only.
    """
    try:
        seal = root.with_name(root.name + SEAL_SUFFIX)
        manifest = root / "manifest.json"
        for path in (seal, manifest):
            status = path.lstat()
            if not stat.S_ISREG(status.st_mode) or not unwritable(status):
                return False
        if seal.lstat().st_size > 128 or not unwritable(root.lstat()):
            return False
        if mounted_read_only and not read_only(root):
            return False
        if seal.read_text().strip() != digest(manifest):
            return False
        files = read_json(manifest)["files"]
        require(isinstance(files, dict) and 1 <= len(files) <= 4096, "Invalid package inventory")
        require("manifest.json" not in files, "A manifest cannot list itself")
        trusted = {}
        directories = set()
        for name, sha in files.items():
            require(isinstance(sha, str) and HASH.fullmatch(sha), "Invalid package hash")
            path = safe_path(root, name)
            status = path.lstat()
            if not stat.S_ISREG(status.st_mode) or not unwritable(status):
                return False
            directories.update(parent for parent in path.parents if root in parent.parents)
            trusted[(str(path), status.st_ino, status.st_size, status.st_mtime_ns)] = sha
        if not all(unwritable(directory.lstat()) for directory in directories):
            return False
    except (OSError, ValueError, KeyError, TypeError, RecursionError):
        return False
    for key, sha in trusted.items():
        _DIGESTS.setdefault(key, sha)
    return True


def json_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "Duplicate JSON key")
        result[key] = value
    return result


def read_json(path):
    require(path.stat().st_size <= 8 * 1024 * 1024, "JSON artifact exceeds bound")
    return json.loads(path.read_text(), object_pairs_hook=json_object)


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def identity_source(root):
    if not re.search(r"^system-identity\s*=", (root / "Cargo.toml").read_text(), re.M):
        return None
    bundled = root / "shared/identity"
    source = bundled if bundled.exists() else root.parent.parent / "packages/identity"
    require(source.is_dir() and not source.is_symlink(), "Shared identity source is required")
    return source


def kit_source(root):
    bundled = root / KIT_FILE
    source = bundled if bundled.exists() else root.parent / KIT_CHECKOUT
    require(source.is_file() and not source.is_symlink(), "The agent kit's thread-writing rules are required")
    return source


def authored_source(root, name):
    if name.startswith(IDENTITY_PREFIX):
        return identity_source(root) / name[len(IDENTITY_PREFIX):]
    if name == KIT_FILE:
        return kit_source(root)
    return root / name


def embedded_sources(src):
    """The files under `src` that a Rust file under it embeds with include_str!."""
    src = src.absolute()
    found = set()
    for source in sorted(src.rglob("*.rs")) if src.is_dir() else ():
        rust = source.read_text(encoding="utf-8")
        targets = [source.parent / target for target in EMBEDDED_SOURCE.findall(rust)]
        targets.extend(src / target for target in MANIFEST_SOURCE.findall(rust) if not target.startswith("/"))
        for target in targets:
            path = pathlib.Path(os.path.normpath(target))
            if path.is_relative_to(src):
                found.add(path)
    return found


def source_files(root, generated=False):
    paths = [root / name for name in SOURCE_FILES]
    embedded = embedded_sources(root / "src")
    for name in SOURCE_ROOTS:
        for path in sorted((root / name).rglob("*")):
            if name == "delivery" and ".adam" in path.relative_to(root).parts:
                continue
            require(not path.is_symlink(), "Authored source must not contain symlinks")
            if path.is_file():
                if name == "vendor" and path.name == "Cargo.lock":
                    # The application lock owns resolution; dependency test locks are disposable.
                    continue
                require("private" not in path.relative_to(root).parts,
                        "Private state cannot enter authored snapshot")
                derived = name == "extensions" and path.name in ("_manifest.json", "discovery-manifest.json")
                if derived and not generated:
                    continue
                require(path.suffix in (".rs", ".md", ".toml") or path.name in (".gitignore", "LICENSE")
                        or path.relative_to(root).as_posix() in QUALIFICATION_SOURCE_FILES
                        or (name == "src" and pathlib.Path(os.path.normpath(path.absolute())) in embedded)
                        or (name == "vendor" and path.name in ("LICENSE.txt", "NOTICE.txt"))
                        or (name == "extensions" and path.name == "Cargo.lock")
                        or (name == "sandbox" and (path.suffix in (".sh", ".js") or path.name == "contract"))
                        or path.relative_to(root).as_posix() in ("vendor/upstream-sha256.json", "vendor/audit.json", "vendor/active-dependencies.json")
                        or (derived and generated), "Unrecognized authored source file")
                paths.append(path)
    require(all(path.is_file() for path in paths), "Required application source missing")
    result = {path.relative_to(root).as_posix(): digest(path) for path in sorted(paths)}
    identity = identity_source(root)
    if identity:
        require((identity / "Cargo.toml").is_file(), "Shared identity manifest is required")
        for path in sorted(identity.rglob("*")):
            require(not path.is_symlink(), "Shared identity source must not contain symlinks")
            if path.is_file():
                require(path.name in ("Cargo.toml", "LICENSE") or path.suffix == ".rs", "Unrecognized shared identity source")
                result[IDENTITY_PREFIX + path.relative_to(identity).as_posix()] = digest(path)
    result[KIT_FILE] = digest(kit_source(root))
    return result


def source_digest(files):
    return hashlib.sha256(canonical(files)).hexdigest()


def sync_file(source, target, expected=None):
    """Write target only when its bytes differ.

    Cargo decides freshness from mtimes, so an unchanged file must keep its old
    one. A changed file is replaced, never edited, because a previous package
    left it read-only."""
    if target.is_dir() and not target.is_symlink():
        shutil.rmtree(target)
    elif target.is_symlink():
        target.unlink()
    if target.is_file() and digest(target) == (expected or digest(source)):
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    pending = target.with_name("." + target.name + ".staging")
    shutil.copyfile(source, pending)
    os.replace(pending, target)


def prune(destination, keep):
    """Remove files the current inventory no longer names, then emptied directories."""
    for path in sorted(destination.rglob("*"), reverse=True):
        if path.is_symlink() or path.is_file():
            if not keep(path.relative_to(destination).as_posix()):
                path.unlink()
        elif path.is_dir() and not any(path.iterdir()):
            path.rmdir()


def stage_source(root, destination, files, reuse=False):
    """Copy the authored inventory into destination.

    With reuse, destination may hold an earlier stage: unchanged files keep their
    mtimes, so Cargo does not recompile crates whose sources did not change.
    Every file the inventory does not name is removed, including extension
    manifests a build script generated; the script regenerates missing ones."""
    destination.mkdir(parents=True, exist_ok=reuse)
    if reuse:
        prune(destination, lambda name: name in files)
    for name, expected in files.items():
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        source = authored_source(root, name)
        if reuse:
            sync_file(source, target, expected)
        else:
            shutil.copyfile(source, target)
        require(digest(target) == expected, "Authored source changed during staging")


def stage_build_dependencies(app, reuse=False):
    identity = identity_source(app)
    if identity:
        # Preserve the checked-in Cargo paths during compilation. The same
        # sources remain inside app/shared for packaged identity verification.
        destination = app.parent.parent / "packages/identity"
        if not reuse:
            require(not destination.exists(), "Shared build dependency destination already exists")
            shutil.copytree(identity, destination)
            return
        wanted = {path.relative_to(identity).as_posix() for path in identity.rglob("*") if path.is_file()}
        destination.mkdir(parents=True, exist_ok=True)
        prune(destination, lambda name: name in wanted)
        for name in sorted(wanted):
            sync_file(identity / name, destination / name)


def valid_model_id(value, provider="openai"):
    # Match the application's current ExecutionConfig boundary; preserve the
    # exact operator-configured identifier instead of inferring a replacement.
    if not isinstance(value, str) or not 1 <= len(value) <= 128:
        return False
    parts = value.split("/")
    return (len(parts) <= (2 if provider in ("openrouter", "tuara") else 1)
            and all(part not in (".", "..") and re.fullmatch(r"[A-Za-z0-9_.-]+", part) for part in parts))


def valid_execution(execution):
    if not isinstance(execution, dict):
        return False
    fields = {"profile", "modelProvider", "modelId", "contextWindowTokens"}
    if (set(execution) not in (fields, fields | {"sandboxBackend"})
            or execution.get("sandboxBackend", "docker") not in ("docker", "process", "ax", "openshell")
            or execution.get("profile") not in ("studio", "local")
            or execution.get("modelProvider") not in ("chatgpt", "openai", "anthropic", "openrouter", "tuara", "vertex", "bedrock")
            or not valid_model_id(execution.get("modelId"), execution.get("modelProvider"))
            or type(execution.get("contextWindowTokens")) is not int
            or not 4096 <= execution["contextWindowTokens"] <= 2_000_000):
        return False
    return execution["modelProvider"] != "vertex" or (
        execution["modelId"] in VERTEX_MODELS and (
            (execution.get("sandboxBackend") == "openshell" and execution["profile"] == "studio")
            or (execution.get("sandboxBackend") == "process" and execution["profile"] == "local")))


def clean_environment():
    # In particular: no dotenv, provider credentials, Studio config, RUSTFLAGS or
    # CARGO_ENCODED_RUSTFLAGS from the running candidate enters a build/compile.
    names = ("PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "TMPDIR", "SDKROOT",
             "MACOSX_DEPLOYMENT_TARGET", "SYSTEMROOT", "TEMP", "TMP", "SCCACHE_DIR", "SCCACHE_CACHE_SIZE",
             "CARGO_BUILD_JOBS", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
             "http_proxy", "https_proxy", "all_proxy", "no_proxy", "SSL_CERT_FILE", "SSL_CERT_DIR",
             "CARGO_HTTP_PROXY", "CARGO_HTTP_CAINFO")
    return {name: os.environ[name] for name in names if name in os.environ}


def run(arguments, **kwargs):
    return subprocess.run(arguments, check=True, **kwargs)


def sdk_identity(root):
    # Cargo.lock is authoritative for the resolved dependency, not a release label.
    text = (root / "Cargo.lock").read_text()
    blocks = [block for block in text.split("[[package]]")
              if re.search(r'^name = "adam"$', block, re.M)]
    require(len(blocks) == 1, "Exactly one resolved Adam SDK is required")
    block = blocks[0]
    version = re.search(r'^version = "([^"\n]+)"$', block, re.M)
    source = re.search(r'^source = "git\+https://github.com/gethamster/adam.git\?rev=([0-9a-f]{40})#([0-9a-f]{40})"$', block, re.M)
    require(version and source and source[1] == source[2], "Adam SDK must resolve to its exact pinned revision")
    return {"repository": "https://github.com/gethamster/adam.git",
            "gitRevision": source[2], "version": version[1]}


def compiler_identity(app):
    metadata = read_json(app / ".adam/compile/compile-metadata.json")
    require(metadata["status"] == "ready" and metadata["discovery"]["summary"]["errors"] == 0,
            "Only successful compiler snapshots can be packaged")
    for group, names in (("compile", ("manifest", "moduleMap")),
                         ("discovery", ("manifest", "diagnostics"))):
        for name in names:
            record = metadata[group][name]
            path = safe_path(app, record["path"])
            require(digest(path) == record["sha256"], "Compiler snapshot hash mismatch")
    parts = [metadata["compile"]["manifest"]["sha256"],
             metadata["discovery"]["manifest"]["sha256"],
             metadata["discovery"]["diagnostics"]["sha256"],
             metadata["compile"]["moduleMap"]["sha256"]]
    graph = hashlib.sha256(":".join(parts).encode()).hexdigest()
    require(graph == metadata["discovery"]["sourceGraphHash"], "Compiler source graph mismatch")
    return metadata


def safe_path(root, name):
    require(isinstance(name, str) and name, "Invalid package path")
    path = pathlib.PurePosixPath(name)
    require(not path.is_absolute() and ".." not in path.parts and str(path) == name,
            "Package paths must be canonical and relative")
    result = root
    for component in path.parts:
        result = result / component
        require(not result.is_symlink(), "Package paths must not traverse symlinks")
    return result


def inventory(root):
    result = {}
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), "Package must not contain symlinks")
        if path.is_file() and path != root / "manifest.json":
            result[path.relative_to(root).as_posix()] = digest(path)
    return result


def package_revision(source):
    """The line `bin/system-agent.revision` holds: the commit a running agent reports.

    The agent reads it beside its executable at startup (`<executable>.revision`,
    extensions/service-lifecycle/src/version.rs), so no build stamps the commit into the
    binary. The sandbox bundle never carries it: that bundle's digest decides whether a
    sandbox's agent is replaced, and a commit that changes no agent code must not."""
    return source["gitCommit"] + ("-dirty" if source["dirty"] else "") + "\n"


def verify_revision(root, manifest):
    """The revision file names the manifest's commit; older packages have no such file."""
    require(REVISION not in manifest["files"]
            or (root / REVISION).read_text() == package_revision(manifest["source"]),
            "Agent revision file disagrees with the package's source commit")


def deployment_identity(source_graph_hash, binary_hash):
    return "build:" + hashlib.sha256((source_graph_hash + ":" + binary_hash).encode()).hexdigest()[:32]


def compiler_deployment_identity(metadata, binary_hash):
    # Pinned Adam serve::deployment_id prefers the validated compiler source
    # graph, which covers discovery/diagnostics/module map as well as manifest.
    return deployment_identity(metadata["discovery"]["sourceGraphHash"], binary_hash)


def binary_platform(path):
    with path.open("rb") as binary:
        header = binary.read(64)
    if header[:4] == b"\x7fELF":
        require(header[5] in (1, 2), "Invalid ELF executable")
        machine = struct.unpack(("<" if header[5] == 1 else ">") + "H", header[18:20])[0]
        return "Linux", {62: "x86_64", 183: "aarch64"}.get(machine)
    if header[:4] == b"\xcf\xfa\xed\xfe":
        machine = struct.unpack("<I", header[4:8])[0]
        return "Darwin", {0x01000007: "x86_64", 0x0100000c: "arm64"}.get(machine)
    raise ValueError("Only native Linux ELF and macOS Mach-O packages are supported")


def stage_sandbox(stage, app, env, args, runner):
    """The sandbox agent the lifecycle owner delivers (sandbox_bundle.py), from this build.

    Compiles the in-sandbox definitions with the sandbox's own execution profile in the
    staged source (the binary links that exact root) and moves them out before the host
    definitions compile there. With `--verdict`, the bundle also carries that verified
    oss-verdict executable, which must be for this package's platform."""
    sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
    import sandbox_bundle
    local = dict(env, SYSTEM_AGENT_PROFILE="local", SYSTEM_AGENT_SANDBOX_BACKEND="process")
    binary = stage / "bin/system-agent"
    verdict = pathlib.Path(args.verdict).resolve() if args.verdict else None
    if verdict is not None:
        require((verdict / "oss-verdict").is_file()
                and binary_platform(verdict / "oss-verdict") == binary_platform(binary),
                "oss-verdict executable is not for this package's platform")
    with tempfile.TemporaryDirectory(prefix="system-sandbox-") as temporary:
        compiled = pathlib.Path(temporary)
        run([*runner, str(binary), "adam-compile", str(app / "delivery")], cwd=app,
            env=dict(local, SYSTEM_AGENT_ROLE="delivery"), stdout=subprocess.DEVNULL)
        shutil.move(app / "delivery/.adam", compiled / "delivery")
        run([*runner, str(binary), "adam-compile", str(app)], cwd=app, env=local, stdout=subprocess.DEVNULL)
        shutil.move(app / ".adam", compiled / "discovery")
        sandbox_bundle.build(binary, app, compiled / "delivery", compiled / "discovery",
                             args.model_provider, args.model_id, stage / "sandbox", verdict)


def verify_sandbox(root, manifest, executable=True):
    """A Linux package carries the sandbox agent built from its own executable.

    `executable` unpacks the archive to compare the executable inside it. A launch
    skips that: packaging and `verify` already proved it, the archive's own hash is
    in the manifest and was just checked, and unpacking a 100 MB executable took 17
    seconds of each start at a small instance's CPU limit and held it all in memory."""
    names = {name for name in manifest["files"] if name.startswith("sandbox/")}
    if not names:
        require(manifest["platform"]["os"] != "Linux", "Linux package is missing its sandbox agent")
        return
    require(names == {"sandbox/agent.tar.gz", "sandbox/agent.json"}, "Unrecognized sandbox agent payload")
    record = read_json(root / "sandbox/agent.json")
    require(set(record) == {"schemaVersion", "contract", "digest", "archive"} and record["schemaVersion"] == 1
            and isinstance(record["contract"], int) and HASH.fullmatch(record["digest"])
            and record["archive"] == {"name": "agent.tar.gz", "sha256": manifest["files"]["sandbox/agent.tar.gz"],
                                      "bytes": (root / "sandbox/agent.tar.gz").stat().st_size},
            "Sandbox agent record disagrees with its archive")
    if not executable:
        return
    with tarfile.open(root / "sandbox/agent.tar.gz", "r:gz") as archive:
        member = archive.getmember("bin/system-agent")
        require(member.isfile(), "Sandbox agent executable is missing")
        delivered = hashlib.sha256()
        with archive.extractfile(member) as stream:
            for chunk in iter(lambda: stream.read(1 << 20), b""):
                delivered.update(chunk)
    require(delivered.hexdigest() == manifest["artifacts"]["binarySha256"],
            "Sandbox agent is not this package's executable")


@contextlib.contextmanager
def stage_root(directory):
    """A fresh temporary stage, or a persistent one held under an exclusive lock.

    A persistent stage keeps a stable path and unchanged mtimes, so Cargo reuses
    every crate whose sources did not change. Use one directory per execution
    configuration and per Cargo target directory: the binary records this path."""
    if directory is None:
        with tempfile.TemporaryDirectory(prefix="system-native-package-") as temporary:
            yield pathlib.Path(temporary).resolve()
        return
    root = pathlib.Path(directory).resolve()
    root.mkdir(parents=True, exist_ok=True)
    with (root / "stage.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield root


def archive_member(member):
    # Hosted build volumes propagate setgid to new directories. Never ship it.
    if member.isdir():
        member.mode &= ~stat.S_ISGID
    return member


def build(args):
    require(valid_execution({"sandboxBackend": args.sandbox_backend, "profile": args.execution_profile,
                            "modelProvider": args.model_provider, "modelId": args.model_id,
                            "contextWindowTokens": args.context_window}), "Invalid packaged model execution identity")
    require(not args.verdict or platform.system() == "Linux",
            "Only a Linux package delivers a sandbox agent, so only it takes --verdict")
    root = pathlib.Path(__file__).resolve().parent.parent
    files = source_files(root)
    source_hash = source_digest(files)
    commit = run(["git", "rev-parse", "HEAD"], cwd=root, capture_output=True, text=True).stdout.strip()
    dirty = bool(run(["git", "status", "--porcelain"], cwd=root, capture_output=True, text=True).stdout)
    require(not dirty or args.allow_dirty, "Release packaging requires a clean checkout; candidates require --allow-dirty")
    env = clean_environment()
    env.update({"SYSTEM_AGENT_SANDBOX_BACKEND": args.sandbox_backend,
                "SYSTEM_AGENT_PROFILE": args.execution_profile,
                "SYSTEM_AGENT_MODEL_PROVIDER": args.model_provider,
                "SYSTEM_AGENT_MODEL_ID": args.model_id,
                "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS": str(args.context_window)})
    target = run(["rustc", "-vV"], env=env, capture_output=True, text=True).stdout
    rust_target = next(line.split(": ", 1)[1] for line in target.splitlines() if line.startswith("host: "))
    machine = platform.machine()
    runner = []
    if args.target:
        require(rust_target == "x86_64-unknown-linux-gnu", "Cross-build the Linux arm64 package on Linux x86_64")
        rust_target = args.target
        machine = "aarch64"
        runner = ["qemu-aarch64"]
        env.update(CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="aarch64-linux-gnu-gcc",
                   CC_aarch64_unknown_linux_gnu="aarch64-linux-gnu-gcc",
                   CXX_aarch64_unknown_linux_gnu="aarch64-linux-gnu-g++",
                   AR_aarch64_unknown_linux_gnu="aarch64-linux-gnu-ar",
                   PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="/usr/lib/aarch64-linux-gnu/pkgconfig:/usr/share/pkgconfig",
                   PKG_CONFIG_ALLOW_CROSS_aarch64_unknown_linux_gnu="1")
    sdk = sdk_identity(root)
    version = re.search(r'^version = "([^"\n]+)"$', (root / "Cargo.toml").read_text(), re.M)[1]
    out = pathlib.Path(args.output).resolve()
    require(not out.is_relative_to(root / ".adam"), "Output must not be runtime state")
    out.mkdir(parents=True, exist_ok=True)
    with stage_root(args.stage_dir) as temporary:
        # Cargo canonicalizes CARGO_MANIFEST_DIR. Adam's filesystem-backed
        # bindings must name that same root (macOS /var aliases /private/var).
        stage = temporary / f"system-agent-{version}-{rust_target}"
        app = stage / "app"
        reuse = args.stage_dir is not None
        if reuse:
            # One stage tree per target directory: Cargo keys path crates by their path
            # relative to the workspace, so stages of two versions would share fingerprints
            # and a revert could reuse objects built from the other stage. A new version
            # starts from a fresh copy whose mtimes postdate every target entry.
            for other in temporary.iterdir():
                if other.name.startswith("system-agent-") and other != stage and other.is_dir() and not other.is_symlink():
                    shutil.rmtree(other)
            # Only the authored app tree is reused; every package output is rebuilt.
            for name in (stage / "app/.adam", stage / "app/delivery/.adam", stage / "bin", stage / "sandbox"):
                if name.exists():
                    shutil.rmtree(name)
            for name in (stage / "manifest.json", stage / "manifest.schema.json"):
                name.unlink(missing_ok=True)
            if stage.exists():
                prune(stage, lambda name: name.startswith("app/"))
        stage_source(root, app, files, reuse=reuse)
        stage_build_dependencies(app, reuse=reuse)
        # No Adam CLI build helper: it would import development env files.
        cache = pathlib.Path(args.target_dir).resolve() if args.target_dir else root / "target"
        binaries = ["--bin", APPLICATION]
        if args.sandbox_backend == "ax":
            binaries += ["--bin", "system-ax-sandbox"]
        if args.target:
            binaries += ["--target", rust_target]
        run(["cargo", "build", "--locked", "--profile", args.profile, *binaries,
             "--target-dir", str(cache)], cwd=app, env=env)
        if args.target:
            cache = cache / rust_target
        binary = cache / ("debug" if args.profile == "dev" else "release") / APPLICATION
        (stage / "bin").mkdir()
        shutil.copyfile(binary, stage / "bin/system-agent")
        (stage / "bin/system-agent").chmod(0o555)
        if args.sandbox_backend == "ax":
            actor = binary.parent / "system-ax-sandbox"
            require(binary_platform(actor) == (platform.system(), machine),
                    "AX actor binary platform disagrees")
            shutil.copyfile(actor, stage / "bin/system-ax-sandbox")
            (stage / "bin/system-ax-sandbox").chmod(0o555)
        if platform.system() == "Linux":
            stage_sandbox(stage, app, env, args, runner)
        run([*runner, str(stage / "bin/system-agent"), "adam-compile", str(app)], cwd=app,
            env=env, stdout=subprocess.DEVNULL)
        metadata = compiler_identity(app)
        require(metadata["generator"]["version"] == sdk["version"], "Compiler and linked SDK versions disagree")
        require(source_files(root) == files, "Application sources changed while packaging")
        # Extension build helpers may write derived Rust sources. Record those too.
        packaged_source = source_files(app, generated=True)
        require(all(packaged_source.get(name) == sha for name, sha in files.items()),
                "Authored snapshot changed during build")
        require({p.name for p in (app / ".adam").iterdir()} == {"compile", "discovery"},
                "Compiler output contains unexpected runtime state")
        helper = stage / "bin/native_package.py"
        shutil.copyfile(pathlib.Path(__file__), helper)
        helper.chmod(0o555)
        (stage / REVISION).write_text(package_revision({"gitCommit": commit, "dirty": dirty}))
        shutil.copyfile(root / "docs/native-package.schema.json", stage / "manifest.schema.json")
        require(binary_platform(stage / "bin/system-agent") == (platform.system(), machine),
                "Built executable does not match the package target")
        binary_hash = digest(stage / "bin/system-agent")
        manifest_hash = metadata["compile"]["manifest"]["sha256"]
        manifest = {"formatVersion": 1,
                    "application": {"id": APPLICATION, "version": version,
                                    "revision": "source:" + source_hash},
                    "source": {"gitCommit": commit, "dirty": dirty, "sha256": source_hash,
                               "files": files, "packagedFiles": packaged_source},
                    "adamSdk": sdk,
                    "platform": {"rustTarget": rust_target, "os": platform.system(),
                                 "architecture": machine},
                    "build": {"profile": args.profile, "rustc": target.splitlines()[0],
                              "execution": {"sandboxBackend": args.sandbox_backend, "profile": args.execution_profile,
                                            "modelProvider": args.model_provider,
                                            "modelId": args.model_id, "contextWindowTokens": args.context_window}},
                    "artifacts": {"binarySha256": binary_hash, "compiledManifestSha256": manifest_hash,
                                  "sourceGraphSha256": metadata["discovery"]["sourceGraphHash"],
                                  "nativeDeploymentId": compiler_deployment_identity(metadata, binary_hash),
                                  **({"sandboxActorSha256": digest(stage / "bin/system-ax-sandbox")} if args.sandbox_backend == "ax" else {})},
                    "files": inventory(stage)}
        (stage / "manifest.json").write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n")
        for path in stage.rglob("*"):
            if path.is_file():
                path.chmod(0o555 if path.parent == stage / "bin" and path != stage / REVISION else 0o444)
        (stage / "manifest.json").chmod(0o444)
        verify(stage)
        archive = out / (stage.name + ".tar.gz")
        require(not archive.exists(), "Refuse to replace an existing package")
        with tarfile.open(archive, "w:gz") as tar:
            tar.add(stage, arcname=stage.name, filter=archive_member)
        checksum = digest(archive)
        archive.with_suffix(archive.suffix + ".sha256").write_text(checksum + "  " + archive.name + "\n")
        print(json.dumps({"archive": str(archive), "sha256": checksum,
                          "applicationRevision": manifest["application"]["revision"],
                          "nativeDeploymentId": manifest["artifacts"]["nativeDeploymentId"]}))


def verify(root, expected_manifest=None, sandbox_executable=True):
    require(root.is_dir() and not root.is_symlink(), "Package root must be a directory")
    if expected_manifest:
        require(HASH.fullmatch(expected_manifest) and digest(root / "manifest.json") == expected_manifest,
                "Trusted manifest checksum disagrees")
    manifest = read_json(root / "manifest.json")
    require(set(manifest) == {"formatVersion", "application", "source", "adamSdk", "platform", "build", "artifacts", "files"},
            "Unknown package manifest contract")
    require(manifest["formatVersion"] == 1 and manifest["application"]["id"] == APPLICATION,
            "Unknown application package")
    keys = {"application": {"id", "version", "revision"},
            "source": {"gitCommit", "dirty", "sha256", "files", "packagedFiles"},
            "adamSdk": {"repository", "gitRevision", "version"},
            "platform": {"rustTarget", "os", "architecture"},
            "build": {"profile", "rustc", "execution"},
            "artifacts": {"binarySha256", "compiledManifestSha256", "sourceGraphSha256", "nativeDeploymentId"}}
    if manifest["build"]["execution"].get("sandboxBackend") == "ax":
        keys["artifacts"] = keys["artifacts"] | {"sandboxActorSha256"}
    require(all(isinstance(manifest[name], dict) and set(manifest[name]) == fields
                for name, fields in keys.items()), "Unknown package identity fields")
    execution = manifest["build"]["execution"]
    require(valid_execution(execution), "Invalid packaged model execution identity")
    require(isinstance(manifest["files"], dict) and 1 <= len(manifest["files"]) <= 4096,
            "Invalid package inventory")
    for name, sha in manifest["files"].items():
        require(isinstance(sha, str) and HASH.fullmatch(sha), "Invalid package hash")
        require(digest(safe_path(root, name)) == sha, "Package file hash mismatch: " + name)
    require(inventory(root) == manifest["files"], "Package contains missing or unlisted files")
    app = root / "app"
    sources = manifest["source"]
    allowed = {"bin/system-agent", REVISION, "bin/native_package.py", "manifest.schema.json",
               "sandbox/agent.tar.gz", "sandbox/agent.json"}
    if execution.get("sandboxBackend") == "ax":
        allowed.add("bin/system-ax-sandbox")
    allowed.update("app/" + name for name in sources["packagedFiles"])
    for name in manifest["files"]:
        require(name in allowed or name.startswith(("app/.adam/compile/", "app/.adam/discovery/")),
                "Unrecognized package payload")
        require(pathlib.PurePosixPath(name).name not in (".env", "auth.json", "oauth.secret")
                and not name.endswith((".db", ".sqlite", ".sqlite3", ".env")),
                "Private runtime material cannot enter a package")
    verify_revision(root, manifest)
    verify_sandbox(root, manifest, sandbox_executable)
    require(source_digest(sources["files"]) == sources["sha256"], "Authored source identity disagrees")
    require(source_files(app, generated=True) == sources["packagedFiles"], "Packaged authored snapshot disagrees")
    require(all(sources["packagedFiles"].get(name) == sha for name, sha in sources["files"].items()),
            "Original and packaged authored sources disagree")
    require(manifest["application"]["revision"] == "source:" + sources["sha256"], "Application revision disagrees")
    require(sdk_identity(app) == manifest["adamSdk"], "Resolved SDK identity disagrees")
    metadata = compiler_identity(app)
    artifacts = manifest["artifacts"]
    require(binary_platform(root / "bin/system-agent") == (manifest["platform"]["os"], manifest["platform"]["architecture"]),
            "Native binary platform disagrees")
    require(digest(root / "bin/system-agent") == artifacts["binarySha256"], "Native binary identity disagrees")
    if execution.get("sandboxBackend") == "ax":
        require(binary_platform(root / "bin/system-ax-sandbox") == (manifest["platform"]["os"], manifest["platform"]["architecture"])
                and digest(root / "bin/system-ax-sandbox") == artifacts["sandboxActorSha256"],
                "AX actor binary platform or identity disagrees")
    require(metadata["compile"]["manifest"]["sha256"] == artifacts["compiledManifestSha256"]
            and metadata["discovery"]["sourceGraphHash"] == artifacts["sourceGraphSha256"], "Frozen compiler identity disagrees")
    require(metadata["generator"]["version"] == manifest["adamSdk"]["version"], "Compiler SDK identity disagrees")
    require(compiler_deployment_identity(metadata, artifacts["binarySha256"])
            == artifacts["nativeDeploymentId"], "Native deployment identity disagrees")
    return manifest


def validate_private_path(path, install, helper=None):
    require(path.is_absolute(), "Private state path must be absolute")
    resolved = path.resolve()
    require(not resolved.is_relative_to(install.resolve()),
            "Private state must be outside immutable install")
    # Source launchers may live in a nested application or a Git worktree.
    # Packaged launchers discover their own location, never a former build path.
    for anchor in (install, helper or pathlib.Path(__file__)):
        for parent in (anchor.resolve(), *anchor.resolve().parents):
            if (parent / ".git").exists():
                require(not resolved.is_relative_to(parent), "Private state must be outside checkout")
                break


def private_directory(path):
    require(path.is_absolute(), "State directory must be absolute")
    require(path == path.resolve(), "State directory must be canonical")
    for component in (path, *path.parents):
        require(not component.is_symlink(), "Private state must not traverse symlinks")
    path.mkdir(parents=True, exist_ok=True, mode=0o700)
    require(stat.S_IMODE(path.stat().st_mode) & 0o077 == 0, "State directory must be private (0700)")


def runtime_snapshot(root, state, manifest):
    private_directory(state)
    # The deployment identity covers only the binary and compiled source graph, so
    # packages that differ in other authored files share it. Each application
    # revision gets its own snapshot; otherwise an in-place update finds the previous
    # package's snapshot and refuses it.
    revision = manifest["application"]["revision"]
    require(re.fullmatch(r"source:[0-9a-f]{64}", revision), "Invalid application revision")
    app = safe_path(state, "applications/" + manifest["artifacts"]["nativeDeploymentId"]
                    + "/" + revision.split(":", 1)[1] + "/app")
    if not app.exists():
        app.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        temporary = app.parent / "app.pending"
        require(not temporary.exists(), "Interrupted state installation requires reconciliation")
        shutil.copytree(root / "app", temporary)
        # Frozen files remain read-only. Only runtime-owned .adam state directories
        # are writable; no OAuth vault or native runs are migrated automatically.
        for directory in [temporary, *[p for p in temporary.rglob("*") if p.is_dir()]]:
            directory.chmod(0o700)
        temporary.rename(app)
    require(not app.is_symlink(), "Runtime application must not be a symlink")
    require(source_files(app, generated=True) == manifest["source"]["packagedFiles"],
            "Private authored snapshot disagrees")
    for name, sha in manifest["files"].items():
        if name.startswith("app/"):
            require(digest(safe_path(app, name[4:])) == sha, "Runtime snapshot hash disagrees")
    for name in ("compile", "discovery"):
        expected = {p[4:]: h for p, h in manifest["files"].items() if p.startswith("app/.adam/" + name + "/")}
        actual = {p.relative_to(app).as_posix(): digest(p) for p in (app / ".adam" / name).rglob("*") if p.is_file()}
        require(expected == actual, "Runtime compiler snapshot contains unlisted files")
    return app


def execution_environment(execution):
    """Freeze compiled backend identity; legacy packages retain Docker semantics."""
    return {"SYSTEM_AGENT_SANDBOX_BACKEND": execution.get("sandboxBackend", "docker"),
            "SYSTEM_AGENT_PROFILE": execution["profile"],
            "SYSTEM_AGENT_MODEL_PROVIDER": execution["modelProvider"],
            "SYSTEM_AGENT_MODEL_ID": execution["modelId"],
            "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS": str(execution["contextWindowTokens"])}


def launch_environment(execution, env):
    """AWS ships one signed OpenShell agent for both platform model bindings."""
    selected = execution_environment(execution)
    if (execution["profile"] == "studio" and execution.get("sandboxBackend") == "openshell"
            and execution["modelProvider"] == "bedrock"
            and env.get("SYSTEM_AGENT_MODEL_PROVIDER") == "openrouter"
            and env.get("SYSTEM_AGENT_MODEL_ID") == "particle-ai/particle-1"
            and all(env.get("SYSTEM_AGENT_MODEL_BROKER_" + key) for key in ("URL", "CA_FILE", "TOKEN_FILE"))):
        # The agent validates the broker transport. Never substitute a local API key.
        selected["SYSTEM_AGENT_MODEL_PROVIDER"] = "openrouter"
        selected["SYSTEM_AGENT_MODEL_ID"] = "particle-ai/particle-1"
    return selected


def validate_owner_routes(manifest, env):
    require(env.get("SYSTEM_SETUP_ONLY", "0") in ("0", "1"), "SYSTEM_SETUP_ONLY must be 0 or 1")
    raw = env.get("ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON", "")
    if not raw and env.get("SYSTEM_SETUP_ONLY") == "1":
        return
    require(0 < len(raw) <= 64 * 1024, "Owning organization revision configuration required")
    routes = json.loads(raw, object_pairs_hook=json_object)
    require(isinstance(routes, dict) and routes, "Owning organization revision configuration required")
    require(all(isinstance(value, dict) and value.get("applicationId") == APPLICATION
                and value.get("revision") == manifest["application"]["revision"] for value in routes.values()),
            "Owning application revision disagrees with package")


class StopRequest:
    """A stop request (SIGTERM) that arrives while the launcher works.

    The launcher is the first process of its container, and Linux gives that process
    no default action for SIGTERM: without a handler the request is lost and the
    platform waits its whole stop timeout before it kills the container. The launcher
    records the request and exits at the next step boundary, never inside the
    installation of the application snapshot, which must not be left half written.
    """

    def __init__(self):
        self.requested = bool(_EARLY_STOP)
        signal.signal(signal.SIGTERM, self._record)

    def _record(self, _number, _frame):
        self.requested = True

    def exit_if_requested(self):
        if self.requested:
            sys.exit(128 + signal.SIGTERM)


def launch(args):
    stop = StopRequest()
    root = pathlib.Path(args.package).absolute()
    adopt_seal(root)
    manifest = verify(root, args.manifest_sha256, sandbox_executable=False)
    stop.exit_if_requested()
    require(manifest["platform"]["os"] == platform.system()
            and manifest["platform"]["architecture"] == platform.machine(), "Package platform does not match this host")
    env = os.environ.copy()
    require("SYSTEM_AGENT_EXPECTED_DEPLOYMENT_ID" not in env
            or env["SYSTEM_AGENT_EXPECTED_DEPLOYMENT_ID"] == manifest["artifacts"]["nativeDeploymentId"],
            "Selected native deployment identity disagrees with package")
    execution = manifest["build"]["execution"]
    for key, value in launch_environment(execution, env).items():
        # The package selects the startup model, including after a model upgrade.
        # An installation's previous model must not prevent that package launching.
        if key != "SYSTEM_AGENT_MODEL_ID":
            require(key not in env or env[key] == value, "Runtime execution configuration disagrees: " + key)
        env[key] = value
    if "sandboxBackend" in execution:
        backend = execution["sandboxBackend"]
        require("ADAM_SANDBOX" not in env or env["ADAM_SANDBOX"] == backend,
                "Runtime SDK backend disagrees with compiled package")
        if backend not in ("ax", "openshell"):
            env["ADAM_SANDBOX"] = backend
    validate_owner_routes(manifest, env)
    state = pathlib.Path(env.get("SYSTEM_AGENT_STATE_DIR", ""))
    validate_private_path(state, root)
    app = runtime_snapshot(root, state, manifest)
    stop.exit_if_requested()
    for key, value in {"ADAM_FROZEN_ARTIFACTS": "1", "ADAM_APP_ROOT": str(app)}.items():
        require(key not in env or env[key] == value, "Frozen runtime configuration disagrees: " + key)
        env[key] = value
    env.setdefault("ADAM_DB", str(state / "native-adam.db"))
    database = pathlib.Path(env["ADAM_DB"])
    validate_private_path(database, root)
    spool = pathlib.Path(env.get("SYSTEM_OBSERVATION_SPOOL", ""))
    validate_private_path(spool, root)
    tail = args.arguments[1:] if args.arguments[:1] == ["--"] else args.arguments
    require(not any(arg in ("--app-root", "--cwd", "--dev", "--development") or arg.startswith(("--app-root=", "--cwd=")) for arg in tail),
            "Launcher owns frozen application root and production deployment identity")
    stop.exit_if_requested()
    exec_native(root, app, tail, env)


def exec_native(root, app, tail, env):
    # Bundled SDK sandbox sessions fall back to current_dir for their cache.
    # The launcher must keep those runtime writes outside the immutable install.
    os.chdir(app)
    os.execve(root / "bin/system-agent", [str(root / "bin/system-agent"), "serve", *tail, "--app-root", str(app)], env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    package = commands.add_parser("build")
    package.add_argument("--output", default="target/packages")
    package.add_argument("--target", choices=("aarch64-unknown-linux-gnu",))
    package.add_argument("--target-dir")
    package.add_argument("--stage-dir", help="persistent stage, one per execution configuration and target directory")
    package.add_argument("--profile", choices=("release", "dev"), default="release")
    package.add_argument("--allow-dirty", action="store_true")
    package.add_argument("--verdict", help="a verified oss-verdict build output (oss-verdict and LICENSE) "
                                           "to deliver in the sandbox agent; Linux packages only")
    package.add_argument("--sandbox-backend", choices=("docker", "process", "ax", "openshell"), default="docker")
    package.add_argument("--execution-profile", choices=("studio", "local"), default="studio")
    package.add_argument("--model-provider", choices=("openai", "chatgpt", "anthropic", "openrouter", "tuara", "vertex", "bedrock"), default="chatgpt")
    package.add_argument("--model-id")
    package.add_argument("--context-window", type=int, default=32768)
    for command in ("verify", "launch"):
        sub = commands.add_parser(command)
        sub.add_argument("--package", required=True)
        sub.add_argument("--manifest-sha256")
        if command == "launch":
            sub.add_argument("arguments", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.command == "build":
        if args.model_id is None:
            args.model_id = {"openrouter": "openai/gpt-oss-120b", "tuara": "google/gemini-4-argon", "anthropic": "claude-sonnet-5", "vertex": VERTEX_MODELS[0], "bedrock": "us.anthropic.claude-sonnet-5-5"}.get(args.model_provider, "gpt-6.1-sol")
        require(4096 <= args.context_window <= 2_000_000, "Invalid model context window")
        require(valid_model_id(args.model_id, args.model_provider), "Invalid configured model identifier")
        build(args)
    elif args.command == "launch":
        launch(args)
    else:
        manifest = verify(pathlib.Path(args.package).absolute(), args.manifest_sha256)
        print(json.dumps({"verified": True, "applicationRevision": manifest["application"]["revision"],
                          "nativeDeploymentId": manifest["artifacts"]["nativeDeploymentId"]}))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TypeError, KeyError, OSError, subprocess.CalledProcessError):
        # Never dump environment, credential contents, subprocess output or a
        # private runtime configuration in package diagnostics.
        print("Native package operation failed; verify identities, paths and required configuration.", file=sys.stderr)
        sys.exit(2)
