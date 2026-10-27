#!/usr/bin/env python3
"""Acquire verified upstream AMD64 artifacts on the Foundry builder."""
import argparse
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile
import urllib.request
import uuid
import zipfile

spec = importlib.util.spec_from_file_location("native_host_build", Path(__file__).with_name("native-host-amd64-build.py"))
builder = importlib.util.module_from_spec(spec)
spec.loader.exec_module(builder)
producer = builder.producer
MAX_DOWNLOAD = 1024**3
MAX_EXPANDED = 8 * 1024**3


def verify_input(path,row):
    if "sha256" in row:
        producer.require(re.fullmatch(r"[0-9a-f]{64}",row["sha256"]) and producer.sha(path) == row["sha256"], "Upstream SHA256 differs")
        return
    integrity = row.get("integrity", "")
    producer.require(integrity.startswith("sha512-"), "Pinned upstream SHA256 or npm SHA512 required")
    try:
        expected = base64.b64decode(integrity[7:],validate=True)
    except ValueError as error:
        raise ValueError("Invalid npm integrity") from error
    digest = hashlib.sha512()
    with Path(path).open("rb") as stream:
        for block in iter(lambda:stream.read(1024*1024),b""): digest.update(block)
    producer.require(len(expected) == 64 and digest.digest() == expected, "Upstream SHA512 differs")


def member_path(root,name):
    path = PurePosixPath(name)
    producer.require(name and not path.is_absolute() and ".." not in path.parts and "\\" not in name
                     and not any(ord(character)<32 for character in name), "Unsafe upstream archive path")
    return root.joinpath(*path.parts)


def extract(path,root):
    root.mkdir(parents=True,exist_ok=False)
    seen,links,total = set(),[],0
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as archive:
            for member in archive.infolist():
                destination = member_path(root,member.filename)
                mode = member.external_attr >> 16
                producer.require(not stat.S_ISLNK(mode),"ZIP links require explicit normalization")
                producer.require(member.filename not in seen,"Duplicate upstream archive member")
                seen.add(member.filename)
                total += member.file_size
                producer.require(len(seen)<=300000 and total<=MAX_EXPANDED,"Upstream archive exceeds limits")
                if member.is_dir(): destination.mkdir(parents=True,exist_ok=True)
                else:
                    destination.parent.mkdir(parents=True,exist_ok=True)
                    with archive.open(member) as source,destination.open("xb") as output: shutil.copyfileobj(source,output)
                    destination.chmod(0o755 if mode & 0o111 else 0o644)
        return
    with tarfile.open(path) as archive:
        for member in archive:
            destination = member_path(root,member.name)
            canonical = destination.relative_to(root).as_posix()
            producer.require(canonical not in seen,"Duplicate upstream archive member")
            seen.add(canonical)
            total += member.size
            producer.require(len(seen)<=300000 and total<=MAX_EXPANDED,"Upstream archive exceeds limits")
            producer.require(member.isdir() or member.isfile() or member.issym() or member.islnk(),"Upstream special file rejected")
            producer.require(not member.mode & 0o7000,"Privileged upstream archive member rejected")
            if member.isdir(): destination.mkdir(parents=True,exist_ok=True)
            elif member.isfile():
                destination.parent.mkdir(parents=True,exist_ok=True)
                with archive.extractfile(member) as source,destination.open("xb") as output: shutil.copyfileobj(source,output)
                destination.chmod(0o755 if member.mode & 0o111 else 0o644)
            else: links.append((destination,member))
    # No link exists while archive files are written, so directory symlinks can
    # never redirect an extraction. All links are resolved within this new root.
    for destination,member in links:
        producer.require(not PurePosixPath(member.linkname).is_absolute(),"Absolute upstream link rejected")
        selected = (destination.parent / member.linkname) if member.issym() else member_path(root,member.linkname)
        producer.require(selected.resolve().is_relative_to(root.resolve()),"Upstream link escapes extraction")
        destination.parent.mkdir(parents=True,exist_ok=True)
        if member.issym(): destination.symlink_to(member.linkname)
        else:
            producer.require(selected.is_file() and not selected.is_symlink(),"Unsafe upstream hard link")
            shutil.copy2(selected,destination)


def acquire(row,cache,label):
    producer.require(row["url"].startswith("https://"),"Upstream acquisition requires HTTPS")
    cache.mkdir(parents=True,exist_ok=True)
    identity = row.get("sha256") or hashlib.sha256(row.get("integrity","").encode()).hexdigest()
    path = cache / (label + "-" + identity[:20])
    if not path.exists():
        pending = path.with_suffix(".pending")
        with urllib.request.urlopen(row["url"],timeout=60) as source,pending.open("xb") as output:
            producer.require(source.url.startswith("https://"),"Upstream redirect downgraded HTTPS")
            size = 0
            for block in iter(lambda:source.read(1024*1024),b""):
                size += len(block)
                producer.require(size<=MAX_DOWNLOAD,"Upstream download exceeds bound")
                output.write(block)
        verify_input(pending,row)
        pending.rename(path)
    producer.require(path.is_file() and not path.is_symlink(),"Cached upstream input must be regular")
    verify_input(path,row)
    return path,{"path":str(path),"sha256":producer.sha(path),"bytes":path.stat().st_size,"url":row["url"]}


def single_directory(root):
    roots = list(root.iterdir())
    producer.require(len(roots)==1 and roots[0].is_dir(),"Expected one upstream package root")
    return roots[0]


def native_go_objects(root):
    removed=[]
    foreign_os=re.compile(r"(?:^|_)(?:aix|android|darwin|dragonfly|freebsd|illumos|ios|js|netbsd|openbsd|plan9|solaris|wasip1|windows)(?:_|\.)")
    for path in sorted(root.rglob("*.syso")):
        with path.open("rb") as stream: header=stream.read(20)
        native=(len(header)==20 and header[:6]==b"\x7fELF\x02\x01" and header[7] in (0,3)
                and struct.unpack("<H",header[18:20])[0]==62 and not foreign_os.search(path.name))
        if not native:
            removed.append({"path":path.relative_to(root).as_posix(),"sha256":producer.sha(path)})
            path.unlink()
    return removed


def verify_horde(manifest,signature,key):
    result = subprocess.run(["openssl","pkeyutl","-verify","-pubin","-inkey",str(key),"-rawin",
                             "-in",str(manifest),"-sigfile",str(signature)],capture_output=True)
    producer.require(result.returncode==0,"Horde release signature failed against owning source key")
    value = producer.load(manifest)
    producer.require(value.get("version")=="0.6.50" and value.get("protocol")==1,"Unexpected signed Horde release")
    return value


def import_horde(row,plan,cache,work,root,repository):
    pin = plan["components"]["horde"]["sourceCommit"]
    producer.require(pin==row["sourceCommit"],"Horde source pin differs")
    key = work / "source-release-key.pem"
    with key.open("xb") as output:
        subprocess.run(["git","-C",str(repository),"show",pin+":website/public/release-key.pem"],stdout=output,check=True)
    paths,inputs = {},[]
    for name,asset in {"binary":row,**row["metadata"]}.items():
        paths[name],receipt=acquire(asset,cache,"horde-"+name)
        inputs.append(receipt)
    signed = verify_horde(paths["manifest"],paths["signature"],key)
    artifacts={artifact["target"]:artifact for artifact in signed["artifacts"]}
    for target,name in [("x86_64-unknown-linux-musl","binary"),("skills","skills")]:
        producer.require(artifacts.get(target,{}).get("sha256")==producer.sha(paths[name]),"Signed Horde artifact digest differs")
    inputs.append({"path":str(key),"sha256":producer.sha(key),"bytes":key.stat().st_size,"sourceCommit":pin,
                   "sourceTree":builder.capture(["git","-C",repository,"rev-parse",pin+"^{tree}"],work),
                   "sourcePath":"website/public/release-key.pem"})
    extract(paths["binary"],work / "binary")
    candidates=[p for p in (work / "binary").rglob("horde") if p.is_file()]
    producer.require(len(candidates)==1,"Horde native binary missing")
    builder.copy_binary(candidates[0],root,"horde")
    extract(paths["skills"],work / "skills")
    builder.copy_plain(work / "skills/skills",root / "bin/skills")
    return inputs


def preserve_postgresql_prefix(root,work):
    if root.exists():
        producer.require(root.is_dir() and not root.is_symlink(),"PostgreSQL prefix must be a real directory")
        root.rename(work / ("retained-prefix-"+uuid.uuid4().hex))


def installed_postgresql_identity(root):
    files,aliases={},{}
    for path in sorted(root.rglob("*")):
        selected=path.resolve(strict=True)
        producer.require(selected.is_relative_to(root.resolve()),"PostgreSQL alias escapes owning installation")
        if selected.is_dir():
            producer.require(not path.is_symlink(),"PostgreSQL directory aliases require explicit reconciliation")
            continue
        producer.require(selected.is_file(),"PostgreSQL installed prefix contains a special file")
        name=path.relative_to(root).as_posix()
        files[name]={"sha256":producer.sha(selected),"bytes":selected.stat().st_size,
                     "mode":stat.S_IMODE(selected.stat().st_mode)}
        if path.is_symlink(): aliases[name]=os.readlink(path)
    producer.require(files,"PostgreSQL installed prefix is empty")
    return files,aliases


def seal_postgresql_prefix(archive,work,root):
    producer.require(root.is_dir() and not root.is_symlink(),"PostgreSQL prefix must be a real directory")
    compiled=work / "compiled-prefix"
    if compiled.exists():
        compiled.rename(work / ("unrecorded-prefix-"+uuid.uuid4().hex))
    installed,aliases=installed_postgresql_identity(root)
    producer.put(work / "postgresql-compiled-output.json",{"schemaVersion":1,
        "sourceArchiveSha256":producer.sha(archive),"files":installed,"installedAliases":aliases})
    # Normalize only internally owned aliases. Preserve the installed original
    # prefix separately; no initialized database or tenant state is involved.
    builder.copy_plain(root,compiled,owner=root)
    producer.platform_files(compiled)
    producer.require(producer.inventory(compiled)==installed,"PostgreSQL installed bytes changed during normalization")
    preserve_postgresql_prefix(root,work)
    builder.copy_plain(compiled,root,owner=compiled)


def restore_postgresql_prefix(archive,work,root):
    receipt=producer.load(work / "postgresql-compiled-output.json")
    compiled=work / "compiled-prefix"
    producer.require(receipt.get("schemaVersion")==1 and receipt.get("sourceArchiveSha256")==producer.sha(archive)
        and receipt.get("files")==producer.inventory(compiled),"Retained PostgreSQL compiled output receipt differs")
    preserve_postgresql_prefix(root,work)
    builder.copy_plain(compiled,root,owner=compiled)


def verify_postgresql_source(archive,source,work):
    producer.require(source.is_dir() and not source.is_symlink() and source.resolve().is_relative_to(work.resolve()),
                     "PostgreSQL compiled source must remain in its owning work directory")
    with tempfile.TemporaryDirectory(prefix=".postgres-source-proof-",dir=work) as temporary:
        reference=Path(temporary) / "source"
        extract(archive,reference)
        original=single_directory(reference)
        for path in original.rglob("*"):
            if not path.is_file(): continue
            selected=source / path.relative_to(original)
            producer.require(selected.is_file() and selected.resolve().is_relative_to(source.resolve())
                and producer.sha(selected)==producer.sha(path),"Retained PostgreSQL source differs from pinned acquisition")


def postgresql_payload(archive,work,root,package_only):
    receipt=work / "postgresql-compiled-output.json"
    if package_only and receipt.is_file():
        restore_postgresql_prefix(archive,work,root)
        return
    if package_only:
        source=single_directory(work / "extracted")
        verify_postgresql_source(archive,source,work)
        configuration=(source / "src/Makefile.global").read_text()
        prefix=re.search(r"(?m)^prefix\s*=\s*(.+)$",configuration)
        producer.require(prefix and prefix.group(1).strip()==str(root),"Retained PostgreSQL install prefix differs")
        preserve_postgresql_prefix(root,work)
        # Existing compiled work is reused. `make install` may finish an
        # interrupted incremental build, but no fresh configure/full build runs.
        builder.run(["make","install"],source)
    else:
        extract(archive,work / "extracted")
        source=single_directory(work / "extracted")
        builder.run([source / "configure","--prefix="+str(root),"--with-openssl"],source)
        builder.run(["make","-j8"],source)
        builder.run(["make","install"],source)
    seal_postgresql_prefix(archive,work,root)


def normalize(name,path,work,root,*,package_only=False):
    if name=="postgresql":
        postgresql_payload(path,work,root,package_only)
        return
    if name=="minio-client":
        root.mkdir(parents=True)
        builder.copy_plain(path,root / "bin/mc")
        (root / "bin/mc").chmod(0o755)
        return
    extract(path,work / "extracted")
    source=(work / "extracted") if name=="rustfs" else single_directory(work / "extracted")
    if name in ("node","mongodb"):
        builder.copy_plain(source,root)
    elif name=="go":
        # Official GOROOT includes foreign executable test fixtures; no tests or
        # testdata are required to compile native customer applications.
        for entry in sorted(source.rglob("*"),reverse=True):
            if entry.is_dir() and entry.name in ("test","testdata"): shutil.rmtree(entry)
            elif entry.is_file() and entry.name.endswith("_test.go"): entry.unlink()
        removed=native_go_objects(source)
        builder.copy_plain(source,root)
        producer.put(root / "native-normalization.json",{"schemaVersion":1,"removedForeignPrecompiledObjects":removed})
    elif name=="rust":
        builder.run(["sh",source / "install.sh","--prefix="+str(root),
            "--components=rustc,cargo,rust-std-x86_64-unknown-linux-gnu","--disable-ldconfig"],work)
    elif name=="clickhouse":
        executable=source / "usr/bin/clickhouse"
        producer.require(executable.is_file() and executable.stat().st_mode & 0o111,"ClickHouse upstream usr/bin executable missing")
        with executable.open("rb") as stream: header=stream.read(20)
        producer.require(len(header)==20 and header[:6]==b"\x7fELF\x02\x01"
                         and struct.unpack("<H",header[18:20])[0]==62,"ClickHouse executable is not AMD64 ELF")
        builder.copy_binary(executable,root,"clickhouse")
    elif name=="rustfs":
        candidates=[p for p in (work / "extracted").rglob("rustfs") if p.is_file()]
        producer.require(len(candidates)==1,"RustFS executable missing")
        candidates[0].chmod(0o755)
        builder.copy_binary(candidates[0],root,"rustfs")
    elif name=="codex":
        candidates=[p for p in source.rglob("codex") if p.is_file()]
        producer.require(len(candidates)==1,"Codex vendor executable missing")
        vendor=candidates[0].parent.parent
        producer.require(all((vendor / part).exists() for part in ("bin/codex-code-mode-host","codex-path/rg",
            "codex-resources/bwrap","codex-package.json")),"Complete owning Codex vendor package required")
        builder.copy_plain(vendor,root)
    else: raise ValueError("Unsupported dependency import: "+name)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("assets","plan","cache","work","output"): parser.add_argument("--"+name,required=True)
    parser.add_argument("--asset",action="append",required=True)
    parser.add_argument("--horde-source")
    parser.add_argument("--package-only",action="store_true",help="PostgreSQL only: reuse attested compiled prefix or verified existing source/work via incremental make install")
    args=parser.parse_args()
    producer.require(platform.system()=="Linux" and platform.machine() in ("x86_64","amd64"),"Acquire and qualify on the native AMD64 Foundry builder")
    assets,plan=producer.load(args.assets)["assets"],producer.load(args.plan)
    cache,work,output=(Path(getattr(args,key)).resolve() for key in ("cache","work","output"))
    producer.require(not args.package_only or args.asset==["postgresql"],"Dependency package-only supports PostgreSQL alone")
    for name in args.asset:
        producer.require(producer.NAME.fullmatch(name) and name in assets and name in plan["components"],"Invalid asset selection")
        row=assets[name]
        producer.require(row["sourceCommit"]==plan["components"][name]["sourceCommit"],"Asset owning source revision differs: "+name)
        stage,root=work / name,output / name
        if args.package_only:
            producer.require(stage.is_dir() and not stage.is_symlink(),"PostgreSQL retained work directory missing")
        else:
            stage.mkdir(parents=True,exist_ok=False)
            producer.require(not root.exists(),"Payload already exists; reconcile rather than overwrite")
        if name=="horde":
            producer.require(args.horde_source,"Horde requires its owning source Git key anchor")
            inputs=import_horde(row,plan,cache,stage,root,Path(args.horde_source))
        else:
            path,receipt=acquire(row,cache,name)
            normalize(name,path,stage,root,package_only=args.package_only)
            inputs=[receipt]
            if name=="postgresql":
                compiled=stage / "postgresql-compiled-output.json"
                inputs.append({"path":str(compiled),"sha256":producer.sha(compiled),"bytes":compiled.stat().st_size,
                               "kind":"compiled-output-identity"})
        builder.bundle_libraries(root)
        producer.record_payload(plan,name,root,output / (name+".provenance.json"),inputs)


if __name__=="__main__": main()
