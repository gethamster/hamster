#!/usr/bin/env python3
"""Incremental source stages for the complete native AMD64 catalog.

Use a native Linux AMD64 Studio builder with Rust1.98.1, Go1.26.1,
Node24.13.1, pnpm, trunk0.21.14 and the wasm32 Rust target installed.
Source repositories are local Git clones or bundles, with no runtime credentials.
Verified upstream dependency payloads use native-host-amd64.py record separately.
"""
import argparse
import importlib.util
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shutil
import subprocess
import tarfile
import tempfile

spec = importlib.util.spec_from_file_location("native_host_amd64", Path(__file__).with_name("native-host-amd64.py"))
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)


def commands(component, execution=None):
    cargo = ["cargo", "build", "--release", "--locked"]
    recipes = {
        "system-helper": [(".", cargo + ["--bin", "system"])],
        "studio": [("apps/studio/web", ["npm", "ci", "--no-audit", "--no-fund"]),
                   ("apps/studio/web", ["npm", "run", "build"]),
                   (".", cargo + ["--manifest-path", "apps/studio/server/Cargo.toml"])],
        "agent": [(".", ["apps/agent/scripts/package.sh", "--execution-profile", "local",
                          "--sandbox-backend", "process", "--model-provider", "chatgpt",
                          "--model-id", "gpt-6.1-sol", "--output", "{packages}", "--target-dir", "{target}"])],
        "signals": [(".", ["go", "build", "-trimpath", "-ldflags=-s -w", "-o", "{target}/signals", "./cmd/signals"])],
        "releases": [(".", cargo + ["--bin", "releases"])],
        "walgit": [("web", ["pnpm", "install", "--frozen-lockfile"]),
                   ("web", ["pnpm", "run", "build"]),
                   (".", cargo + ["-p", "walgit-cli"])],
        "clickstack": [(".", ["node", ".yarn/releases/yarn-4.13.0.cjs", "install", "--immutable"]),
                       (".", ["node", ".yarn/releases/yarn-4.13.0.cjs", "workspace", "@hyperdx/common-utils", "run", "build"]),
                       (".", ["node", ".yarn/releases/yarn-4.13.0.cjs", "workspace", "@hyperdx/api", "run", "build"]),
                       (".", ["node", ".yarn/releases/yarn-4.13.0.cjs", "workspace", "@hyperdx/app", "run", "build"]),
                       (".", ["node", ".yarn/releases/yarn-4.13.0.cjs", "workspaces", "focus", "@hyperdx/api", "--production"])],
        "native-tools": [(".", ["./Configure", "-n", "linux"]), (".", ["make", "-j2"])],
    }
    producer.require(component in recipes, "Unknown source component")
    if component == "agent" and execution is not None:
        selected = producer.agent_execution(execution)
        return [(".", ["apps/agent/scripts/package.sh", "--execution-profile", selected["profile"],
                       "--sandbox-backend", selected["sandboxBackend"], "--model-provider", selected["modelProvider"],
                       "--model-id", selected["modelId"], "--context-window", str(selected["contextWindowTokens"]),
                       "--output", "{packages}", "--target-dir", "{target}"])]
    return recipes[component]


def copy_plain(source, destination, *, owner=None, ancestors=frozenset(), allow_dangling_build_tools=False):
    """Normalize owned symlinks into plain files; never import outside the root."""
    original=Path(source)
    if allow_dangling_build_tools and owner and original.is_symlink() and not original.exists():
        relative=original.relative_to(owner)
        if original.parent.name==".bin" and "node_modules" in relative.parts[:-1]:
            target=os.readlink(original)
            producer.require(not Path(target).is_absolute() and (original.parent / target).resolve().is_relative_to(Path(owner).resolve()),
                             "Dangling build tool link escapes owning source")
            return [{"path":relative.as_posix(),"target":target}]
    source = original.resolve(strict=True)
    destination = Path(destination)
    owner = Path(owner).resolve(strict=True) if owner else source
    producer.require(source.is_relative_to(owner), "Payload symlink escapes owning source")
    if source.is_file():
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)
        return []
    producer.require(source.is_dir(), "Payload source is not a file or directory")
    producer.require(source not in ancestors, "Payload contains a directory link cycle")
    destination.mkdir(parents=True, exist_ok=False)
    omitted=[]
    for path in sorted(source.iterdir()):
        omitted += copy_plain(path, destination / path.name, owner=owner, ancestors=ancestors | {source},
                              allow_dangling_build_tools=allow_dangling_build_tools)
    return omitted


def run(argv, cwd, env=None):
    subprocess.run([str(argument) for argument in argv], cwd=cwd, env=env, check=True)


def capture(argv, cwd):
    return subprocess.check_output([str(argument) for argument in argv], cwd=cwd, text=True).strip()


def source_tree(repository, revision, work):
    producer.require(producer.COMMIT.fullmatch(revision), "Exact source revision required")
    source = work / "source"
    producer.require(not source.exists(), "Build source exists; reconcile the previous stage")
    run(["git", "clone", "--no-checkout", repository, source], work)
    run(["git", "checkout", "--detach", revision], source)
    producer.require(capture(["git", "rev-parse", "HEAD"], source) == revision, "Source checkout identity differs")
    producer.require(not capture(["git", "status", "--porcelain"], source), "Build requires clean source")
    archive = work / "source.tar"
    run(["git", "archive", "--format=tar", "--output", archive, revision], source)
    return source, {"path": str(archive), "sha256": producer.sha(archive), "bytes": archive.stat().st_size,
                    "sourceCommit": revision, "sourceTree": capture(["git", "rev-parse", "HEAD^{tree}"], source)}


def extract_owned_agent(archive,destination,package_name):
    producer.require(re.fullmatch(r"[A-Za-z0-9_.-]+",package_name),"Unsafe Agent package name")
    destination.mkdir(parents=True,exist_ok=False)
    seen,total=set(),0
    with tarfile.open(archive) as source:
        for member in source:
            relative=PurePosixPath(member.name)
            producer.require(not relative.is_absolute() and ".." not in relative.parts and relative.parts
                and relative.parts[0]==package_name and "\\" not in member.name
                and not any(ord(c)<32 for c in member.name),"Unsafe owning Agent archive path")
            name=relative.as_posix()
            producer.require(name not in seen,"Duplicate owning Agent archive path")
            seen.add(name);total+=member.size
            producer.require(member.size>=0 and len(seen)<=20000 and total<=4*1024**3,"Owning Agent archive exceeds extraction bounds")
            producer.require((member.isdir() or member.isfile()) and not member.mode & 0o7000,
                             "Owning Agent archive contains a link, special file, or privileged mode")
            path=destination.joinpath(*relative.parts)
            if member.isdir(): path.mkdir(parents=True,exist_ok=True)
            else:
                path.parent.mkdir(parents=True,exist_ok=True)
                with source.extractfile(member) as input_file,path.open("xb") as output_file:
                    shutil.copyfileobj(input_file,output_file)
                producer.require(path.stat().st_size==member.size,"Owning Agent archive member truncated")
                path.chmod(member.mode & 0o777)
    producer.require(seen,"Owning Agent archive is empty")


def verify_owned_agent(package,source,expected_commit):
    producer.require(capture(["git","rev-parse","HEAD"],source)==expected_commit
        and not capture(["git","status","--porcelain","--","apps/agent"],source),"Owning Agent source is not the clean selected revision")
    app=source / "apps/agent"
    module_spec=importlib.util.spec_from_file_location("trusted_agent_package",app / "scripts/native_package.py")
    owner=importlib.util.module_from_spec(module_spec)
    module_spec.loader.exec_module(owner)
    manifest=owner.verify(package)
    producer.require(manifest["source"]["gitCommit"]==expected_commit and not manifest["source"]["dirty"]
        and manifest["source"]["files"]==owner.source_files(app),"Owning Agent package source identity differs")
    producer.require(manifest["platform"]=={"os":"Linux","architecture":"x86_64","rustTarget":producer.TARGET},
                     "Owning Agent package platform differs")
    execution=manifest["build"]["execution"]
    producer.require(execution["profile"]=="local" and execution["sandboxBackend"]=="process",
                     "Owning Agent requires the native local process backend")
    return manifest


def materialize_agent_package(packages,source,expected_commit,expected_sha=None):
    archives=list(packages.glob("system-agent-*-"+producer.TARGET+".tar.gz"))
    producer.require(len(archives)==1,"Expected one owning native Agent archive")
    archive=archives[0]
    producer.require(archive.is_file() and not archive.is_symlink() and archive.stat().st_size<=4*1024**3,
                     "Owning Agent archive must be a bounded regular file")
    digest=producer.sha(archive)
    sidecar=archive.with_suffix(archive.suffix+".sha256")
    producer.require(sidecar.is_file() and not sidecar.is_symlink() and sidecar.stat().st_size<1024,
                     "Owning Agent archive checksum receipt missing")
    checksum=sidecar.read_text().split()
    producer.require(checksum==[digest,archive.name],"Owning Agent archive SHA receipt differs")
    producer.require(expected_sha is None or (re.fullmatch(r"[0-9a-f]{64}",expected_sha) and expected_sha==digest),
                     "Owning Agent archive SHA differs from the recorded build receipt")
    package_name=archive.name[:-len(".tar.gz")]
    destination=packages / package_name
    with tempfile.TemporaryDirectory(prefix=".agent-materialize-",dir=packages) as temporary:
        extracted=Path(temporary) / "contents"
        extract_owned_agent(archive,extracted,package_name)
        candidate=extracted / package_name
        manifest=verify_owned_agent(candidate,source,expected_commit)
        manifest_sha=producer.sha(candidate / "manifest.json")
        if destination.exists():
            producer.require(producer.inventory(destination)==producer.inventory(candidate),"Materialized Agent differs from its owning archive")
        else: candidate.rename(destination)
    return destination,{"path":str(archive),"sha256":digest,"bytes":archive.stat().st_size,"sourceCommit":expected_commit,
        "manifestSha256":manifest_sha,"checksumSidecarSha256":producer.sha(sidecar),
        "nativeDeploymentId":manifest["artifacts"]["nativeDeploymentId"],"kind":"owning-native-package"}


def copy_binary(source, root, name):
    producer.require(source.is_file() and source.stat().st_mode & 0o111, "Built binary is missing: " + str(source))
    copy_plain(source, root / "bin" / name)


def stage_payload(name, source, target, packages, root):
    release = target / "release"
    if name in ("system-helper", "studio"):
        copy_plain(source / "LICENSE", root / "LICENSE")
    if name == "system-helper":
        for binary in ("system",):
            copy_binary(release / binary, root, binary)
    elif name == "studio":
        copy_binary(release / "studio", root / "studio", "studio")
        copy_plain(source / "apps/studio/web/dist", root / "studio/web")
        copy_plain(source / "apps/studio/server/crates/studio-db/migrations", root / "studio/migrations")
    elif name == "agent":
        candidates = list(packages.glob("system-agent-*-" + producer.TARGET))
        producer.require(len(candidates) == 1, "Expected one native Agent package")
        copy_plain(candidates[0], root / candidates[0].name)
    elif name == "signals":
        copy_binary(target / "signals", root, "signals")
    elif name == "releases":
        copy_binary(release / name, root, name)
    elif name == "walgit":
        copy_binary(release / "walgit", root, "walgit")
        copy_binary(release / "walgit-server", root, "walgit-server")
        stage_walgit_tools(root)
    elif name == "native-tools":
        copy_binary(source / "lsof", root, "lsof")
        wrap_tool(root,"lsof")
    elif name == "clickstack":
        omitted=copy_plain(source / "node_modules", root / "app/node_modules", owner=source,allow_dangling_build_tools=True)
        for part in ("packages/api", "packages/common-utils"):
            omitted += copy_plain(source / part, root / "app" / part, owner=source,allow_dangling_build_tools=True)
        omitted += copy_plain(source / "packages/app/.next/standalone", root / "web", owner=source,allow_dangling_build_tools=True)
        copy_plain(source / "packages/app/.next/static", root / "web/packages/app/.next/static")
        copy_plain(source / "packages/app/public", root / "web/packages/app/public")
        producer.put(root / "native-normalization.json",{"schemaVersion":1,"omittedDanglingBuildToolLinks":omitted})
    else:
        raise ValueError("Unimplemented source payload")


def stage_walgit_tools(root):
    # Walgit's pack fallback uses the multi-pack reuse mode added in Git 2.47.
    # Bundling an older builder Git can pass startup but fail real fetches.
    version = capture(["git", "version"], root)
    match = re.fullmatch(r"git version (\d+)\.(\d+)\.(\d+)(?:[. -].*)?", version)
    producer.require(match is not None and tuple(map(int, match.groups())) >= (2, 47, 0),
                     "Walgit requires Git 2.47 or newer for multi-pack reuse")
    for tool in ("git", "git-lfs", "sort", "comm"):
        selected = shutil.which(tool)
        producer.require(selected is not None, "Required WALGIT runtime tool missing: " + tool)
        copy_binary(Path(selected), root, tool)
    git_exec = Path(capture(["git", "--exec-path"], root)).resolve()
    producer.require(git_exec.is_relative_to("/usr"), "Git runtime helpers must come from the verified builder package")
    copy_plain(git_exec, root / "libexec/git-core", owner=Path("/usr"))
    copy_plain(Path("/usr/share/git-core/templates"), root / "share/git-core/templates")
    for tool in ("walgit", "walgit-server", "git", "git-lfs", "sort", "comm"):
        wrap_tool(root,tool,git=True,single_pack_reuse=tool in ("walgit", "walgit-server"))


def wrap_tool(root,tool,*,git=False,single_pack_reuse=False):
    producer.require(producer.NAME.fullmatch(tool),"Unsafe runtime tool name")
    binary = root / "bin" / tool
    native = root / "libexec/system-native" / tool
    native.parent.mkdir(parents=True,exist_ok=True)
    binary.rename(native)
    lines=['#!/bin/sh','here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)',
           'export LD_LIBRARY_PATH="$here/../lib"']
    if git: lines.extend(['export GIT_EXEC_PATH="$here/../libexec/git-core"','export GIT_TEMPLATE_DIR="$here/../share/git-core/templates"'])
    # Walgit sets pack.allowPackReuse=multi per repository; Git 2.47 then serves broken
    # packs after pack maintenance replaces packs. Environment config wins over repository
    # config and reaches the git walgit starts. Only walgit's own wrappers set it, so a
    # caller's GIT_CONFIG_* for the bundled git stays its own.
    if single_pack_reuse: lines.append('export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=pack.allowPackReuse GIT_CONFIG_VALUE_0=single')
    lines.append('exec "$here/../libexec/system-native/'+tool+'" "$@"')
    binary.write_text('\n'.join(lines)+'\n')
    binary.chmod(0o755)


def artifact_runpaths(dynamic,binary,root):
    paths=[]
    for group in re.findall(r"\((?:RUNPATH|RPATH)\).*?\[(.*?)\]",dynamic):
        for value in group.split(":"):
            if "$ORIGIN" not in value and "${ORIGIN}" not in value:
                # Absolute OS locations are resolved through the verified
                # builder's ldconfig map, never harvested as artifact paths.
                producer.require(value and Path(value).is_absolute(),"Unsupported relative ELF runtime search path")
                continue
            value=value.replace("${ORIGIN}",str(binary.parent)).replace("$ORIGIN",str(binary.parent))
            producer.require("$" not in value,"Unsupported ELF runtime search variable")
            selected=Path(value).resolve()
            producer.require(selected.is_relative_to(root.resolve()),"ELF runtime search path escapes the verified artifact root")
            paths.append(selected)
    return paths


def resolve_library(name,binary,dynamic,root,owned,available):
    producer.require(Path(name).name==name and name not in (".","..") and "\\" not in name
                     and not any(ord(c)<32 for c in name),"Unsafe ELF dependency name")
    preferred=[directory / name for directory in artifact_runpaths(dynamic,binary,root)
               if (directory / name).is_file()]
    candidates=list(dict.fromkeys([*preferred,*owned.get(name,[])]))
    if candidates:
        producer.require(len({producer.sha(path) for path in candidates})==1,
                         "Ambiguous artifact runtime library with different bytes: "+name)
        return candidates[0],bool(preferred)
    producer.require(name in available,"Runtime library unresolved: "+name)
    return available[name],False


def bundle_libraries(root):
    """Retain non-glibc DT_NEEDED libraries without altering signed binaries.

    Core glibc/loader stay OS-owned, so daily Ubuntu security updates patch them.
    No `ldd` execution of artifact code is needed during acquisition.
    """
    libc = re.compile(r"^(ld-linux|lib(c|m|pthread|dl|rt|resolv|util)\.so)")
    available = {}
    for line in capture(["ldconfig", "-p"], root).splitlines():
        match = re.search(r"^\s*(\S+) .* => (\S+)$", line)
        if match and "x86-64" in line:
            available.setdefault(match[1], Path(match[2]))
    pending = [root / name for name in producer.platform_files(root)]
    owned={}
    for path in pending: owned.setdefault(path.name,[]).append(path)
    seen = set()
    while pending:
        binary = pending.pop()
        if binary in seen:
            continue
        seen.add(binary)
        dynamic=capture(["readelf", "-d", binary], root)
        needed = re.findall(r"\(NEEDED\).*\[(.*?)\]",dynamic)
        if not needed:
            continue
        artifact_runpaths(dynamic,binary,root)
        for name in needed:
            if libc.match(name):
                continue
            destination = root / "lib" / name
            selected,vendor_runpath=resolve_library(name,binary,dynamic,root,owned,available)
            if vendor_runpath:
                # Keep vendor-relative loaders at their verified original path.
                # Moving such an ELF would change the meaning of its $ORIGIN.
                continue
            if destination.exists():
                producer.require(producer.sha(destination)==producer.sha(selected),
                                 "Ambiguous staged runtime library with different bytes: "+name)
            if not destination.exists():
                copy_plain(selected, destination)
                owned.setdefault(name,[]).append(destination)
                pending.append(destination)
    producer.platform_files(root)


def build_outputs(name,source,target,packages):
    names = {"system-helper":["system",], "studio":["studio"], "walgit":["walgit","walgit-server"],
             "releases":["releases"]}
    if name in names: return [target / "release" / binary for binary in names[name]]
    if name=="signals": return [target / "signals"]
    if name=="native-tools": return [source / "lsof"]
    if name=="agent":
        return [path for root in packages.glob("system-agent-*-"+producer.TARGET) for path in producer.files(root)]
    if name=="clickstack": return [source / "packages/api/build/index.js",source / "packages/app/.next/standalone/packages/app/server.js"]
    raise ValueError("Unknown compiled output group")


def output_identity(paths):
    producer.require(paths and all(path.is_file() and not path.is_symlink() for path in paths),"Compiled outputs incomplete")
    return {str(path):{"sha256":producer.sha(path),"bytes":path.stat().st_size} for path in paths}


def build_component(plan, name, sources, work, cache, output, *, package_only=False, tool_inputs=(),agent_package_sha256=None, preparation_inputs=None, preparation_sources=None):
    producer.require(platform.system() == "Linux" and platform.machine() in ("x86_64", "amd64"), "Use a native Linux AMD64 Studio builder")
    producer.require(producer.NAME.fullmatch(name) and name in plan["components"], "Invalid component selection")
    component = plan["components"][name]
    repository = component["repository"]
    producer.require(repository, "Dependency payload requires verified upstream acquisition")
    commands(name, component.get("execution"))  # Validate before creating work.
    if package_only:
        source = work / "source"
        producer.require(capture(["git", "rev-parse", "HEAD"], source) == component["sourceCommit"], "Retained source commit differs")
        archive = work / "source.tar"
        source_input = {"path": str(archive), "sha256": producer.sha(archive), "bytes": archive.stat().st_size,
                        "sourceCommit": component["sourceCommit"],
                        "sourceTree":capture(["git","rev-parse","HEAD^{tree}"],source)}
    else:
        work.mkdir(parents=True, exist_ok=False)
        source, source_input = source_tree(sources / repository, component["sourceCommit"], work)
    if name == 'studio' and (source / 'packages/dependency-preparation').exists():
        producer.require(preparation_inputs is not None and preparation_sources is not None,
                         'Studio requires verified preparation worker and controller inputs')
    target = cache / (repository + "-" + component["sourceCommit"][:12])
    target.mkdir(parents=True, exist_ok=True)
    packages = work / "packages"
    if not package_only:
        packages.mkdir()
    env = {**os.environ, "CARGO_TARGET_DIR": str(target), "CGO_ENABLED": "0", "RUSTUP_TOOLCHAIN": "1.98.1",
           "NEXT_OUTPUT_STANDALONE": "true", "NEXT_PUBLIC_IS_LOCAL_MODE": "false", "NEXT_PUBLIC_THEME": "clickstack",
           "NEXT_TELEMETRY_DISABLED": "1", "ADAM_MODEL_PROVIDER": "anthropic",
           "SOURCE_DATE_EPOCH": capture(["git", "show", "-s", "--format=%ct", "HEAD"], source)}
    if name == "studio":
        env["GIT_SHA"] = source_input["sourceCommit"]
    if name == "walgit":
        # Walgit's release profile keeps full debug info: 373 MB per binary instead of
        # 88 MB. Symbol names stay, so backtraces still name functions.
        env["CARGO_PROFILE_RELEASE_STRIP"] = "debuginfo"
    if not package_only:
        for cwd, argv in commands(name, component.get("execution")):
            run([argument.format(target=target, source=source, packages=packages) for argument in argv], source / cwd, env)
    owning=[]
    recovering_agent=(package_only and name=="agent" and not (work / "build-output.json").exists())
    if name=="agent":
        producer.require(not recovering_agent or agent_package_sha256 is not None,
                         "Agent recovery requires the original owning archive SHA receipt")
        agent_root,receipt=materialize_agent_package(packages,source,component["sourceCommit"],agent_package_sha256)
        if "execution" in component:
            producer.require(producer.load(agent_root / "manifest.json")["build"]["execution"] == component["execution"],
                             "Owning Agent execution differs from its selected plan")
        if recovering_agent: receipt["kind"]="owning-native-package-recovery"
        owning=[receipt]
    identity={"sourceCommit":component["sourceCommit"],"outputs":output_identity(build_outputs(name,source,target,packages))}
    if recovering_agent:
        # The owning packager's genuine archive/manifest is the original
        # attestation. Do not manufacture a prior generic build-output receipt.
        identities=owning
    elif package_only:
        producer.require(producer.load(work / "build-output.json")==identity,
                         "Retained compiled outputs differ from the original source-build receipt")
    else:
        producer.put(work / "build-output.json",identity)
    if not recovering_agent:
        receipt=work / "build-output.json"
        identities=[{"path":str(receipt),"sha256":producer.sha(receipt),"bytes":receipt.stat().st_size,
                     "kind":"compiled-output-identity"},*owning]
    if name == "walgit":
        producer.require(tool_inputs, "Verified git/git-lfs/coreutils acquisition receipts required")
    root = output / name
    producer.require(not root.exists(), "Component payload already exists")
    root.mkdir(parents=True)
    stage_payload(name, source, target, packages, root)
    if name == "clickstack":
        adapter = sources / "system/signals/native/hyperdx-loopback.cjs"
        adapter_source=sources / "system"
        adapter_path="signals/native/hyperdx-loopback.cjs"
        tracked=subprocess.check_output(["git","show","HEAD:"+adapter_path],cwd=adapter_source)
        producer.require(adapter.read_bytes()==tracked,"ClickStack adapter differs from its owning System source")
        copy_plain(adapter, root / "adapters/hyperdx-loopback.cjs")
        tool_inputs=[*tool_inputs,{"path":str(adapter),"sha256":producer.sha(adapter),"bytes":adapter.stat().st_size,
            "sourceCommit":capture(["git","rev-parse","HEAD"],adapter_source),
            "sourceTree":capture(["git","rev-parse","HEAD^{tree}"],adapter_source),"sourcePath":adapter_path}]
    if name == 'studio' and (source / 'packages/dependency-preparation').exists():
        spec = importlib.util.spec_from_file_location('native_preparation_package', source / 'scripts/dependency-preparation-package.py')
        preparation = importlib.util.module_from_spec(spec); spec.loader.exec_module(preparation)
        tool_inputs = [*tool_inputs, *preparation.stage_inputs(source, preparation_inputs, preparation_sources,
            root / 'studio/lib/dependency-preparation', 'linux/amd64')]
    bundle_libraries(root)
    producer.record_payload(plan, name, root, output / (name + ".provenance.json"), [source_input,*identities,*tool_inputs])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan", required=True)
    parser.add_argument("--sources", required=True, help="Directory with system/signals/releases/walgit/hyperdx Git inputs")
    parser.add_argument("--component", required=True, action="append")
    parser.add_argument("--work", required=True)
    parser.add_argument("--cache", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--preparation-inputs", type=Path, help="Verified retained worker artifact inputs")
    parser.add_argument("--preparation-sources", type=Path, help="Verified frozen SRE source bundle inputs")
    parser.add_argument("--package-only", action="store_true", help="Reuse retained compiled outputs; stage a fresh output directory")
    parser.add_argument("--tool-inputs", help="JSON acquisition receipts for verified Git, Git LFS and coreutils packages")
    parser.add_argument("--agent-package-sha256",help="Original owning archive SHA for Agent recovery without a generic build-output receipt")
    args = parser.parse_args()
    plan = producer.load(args.plan)
    paths = {key: Path(getattr(args, key)).resolve() for key in ("sources", "work", "cache", "output")}
    for name in args.component:
        build_component(plan, name, paths["sources"], paths["work"] / name, paths["cache"], paths["output"],
                        package_only=args.package_only, tool_inputs=producer.load(args.tool_inputs) if args.tool_inputs else (),
                        agent_package_sha256=args.agent_package_sha256, preparation_inputs=args.preparation_inputs,
                        preparation_sources=args.preparation_sources)


if __name__ == "__main__":
    main()
