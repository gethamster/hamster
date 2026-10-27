#!/usr/bin/env python3
import base64
import hashlib
import importlib.util
import io
import struct
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("native_host_import", Path(__file__).with_name("native-host-amd64-import.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class DependencyImportTests(unittest.TestCase):
    def postgres_prefix(self,root):
        (root / "bin").mkdir(parents=True)
        (root / "lib").mkdir()
        binary=b"\x7fELF\x02\x01"+b"\0"*12+struct.pack("<H",62)
        (root / "bin/postgres").write_bytes(binary)
        (root / "bin/postgres").chmod(0o755)
        (root / "lib/libecpg.so.6.18").write_bytes(binary+b"library")
        (root / "lib/libecpg.so").symlink_to("libecpg.so.6.18")

    def test_postgresql_seals_real_installed_bytes_then_normalizes_internal_aliases(self):
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary); work=base / "work";work.mkdir()
            source=base / "source.tar";source.write_bytes(b"source acquisition")
            root=base / "postgresql";self.postgres_prefix(root)
            original=(root / "bin/postgres").read_bytes()
            module.seal_postgresql_prefix(source,work,root)
            self.assertFalse((root / "lib/libecpg.so").is_symlink())
            self.assertEqual((root / "lib/libecpg.so").read_bytes(),(root / "lib/libecpg.so.6.18").read_bytes())
            self.assertEqual((root / "bin/postgres").read_bytes(),original)
            module.restore_postgresql_prefix(source,work,root)
            (work / "compiled-prefix/bin/postgres").write_bytes(b"tampered")
            with self.assertRaisesRegex(ValueError,"compiled"):
                module.restore_postgresql_prefix(source,work,root)
            self.assertEqual((root / "bin/postgres").read_bytes(),original)

    def test_postgresql_prefix_links_must_remain_inside_its_own_installation(self):
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary); work=base / "work";work.mkdir()
            source=base / "source.tar";source.write_bytes(b"source acquisition")
            root=base / "postgresql";self.postgres_prefix(root)
            (root / "lib/escape").symlink_to("/etc/passwd")
            with self.assertRaisesRegex(ValueError,"escapes"):
                module.seal_postgresql_prefix(source,work,root)

    def test_legacy_postgresql_recovery_reinstalls_verified_existing_work_without_reconfigure(self):
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary);work=base / "work";work.mkdir()
            archive=base / "source.tar"
            with tarfile.open(archive,"w") as output:
                member=tarfile.TarInfo("postgresql-17.11/source.c");member.size=6
                output.addfile(member,io.BytesIO(b"source"))
            module.extract(archive,work / "extracted")
            source=work / "extracted/postgresql-17.11"
            (source / "src").mkdir()
            root=base / "postgresql"
            (source / "src/Makefile.global").write_text("prefix = "+str(root)+"\n")
            self.postgres_prefix(root)
            def install(argv,cwd):
                self.assertEqual(argv,["make","install"])
                self.assertEqual(cwd,source)
                self.postgres_prefix(root)
            with patch.object(module.builder,"run",side_effect=install) as command:
                module.postgresql_payload(archive,work,root,True)
            self.assertEqual(command.call_count,1)
            self.assertTrue((work / "postgresql-compiled-output.json").is_file())
            self.assertFalse((root / "lib/libecpg.so").is_symlink())
            (source / "source.c").write_bytes(b"tampered")
            with self.assertRaisesRegex(ValueError,"source differs"):
                module.verify_postgresql_source(archive,source,work)

    def test_clickhouse_uses_the_real_upstream_binary_path_not_shell_completion(self):
        with tempfile.TemporaryDirectory() as temporary:
            base=Path(temporary)
            archive_path=base / "clickhouse.tar"
            binary=b"\x7fELF\x02\x01"+b"\0"*12+struct.pack("<H",62)
            with tarfile.open(archive_path,"w") as archive:
                for path,data,mode in [("usr/bin/clickhouse",binary,0o755),
                    ("usr/share/bash-completion/completions/clickhouse",b"# completion",0o644)]:
                    member=tarfile.TarInfo("clickhouse-common-static-26.8.17.4/"+path)
                    member.size,member.mode=len(data),mode
                    archive.addfile(member,io.BytesIO(data))
            module.normalize("clickhouse",archive_path,base / "work",base / "output")
            self.assertEqual((base / "output/bin/clickhouse").read_bytes(),binary)
    def test_go_keeps_native_boring_crypto_object_and_removes_foreign_precompiled_object(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            objects=root / "src/crypto/internal/boring/syso"
            objects.mkdir(parents=True)
            (objects / "goboringcrypto_linux_amd64.syso").write_bytes(b"\x7fELF\x02\x01"+b"\0"*12+struct.pack("<H",62))
            (objects / "goboringcrypto_linux_arm64.syso").write_bytes(b"\x7fELF\x02\x01"+b"\0"*12+struct.pack("<H",183))
            module.native_go_objects(root)
            self.assertTrue((objects / "goboringcrypto_linux_amd64.syso").exists())
            self.assertFalse((objects / "goboringcrypto_linux_arm64.syso").exists())

    def test_go_race_objects_retain_only_native_linux_amd64(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary)
            objects=root / "src/runtime/race/internal/amd64v1"
            objects.mkdir(parents=True)
            native=b"\x7fELF\x02\x01"+b"\0"*12+struct.pack("<H",62)
            for name,data in {"race_linux.syso":native,"race_darwin.syso":b"\xcf\xfa\xed\xfe"+b"\0"*16,
                "race_windows.syso":b"\x64\x86"+b"\0"*18,"race_linux_arm64.syso":native[:18]+struct.pack("<H",183),
                "race_freebsd.syso":native}.items(): (objects / name).write_bytes(data)
            module.native_go_objects(root)
            self.assertEqual([path.name for path in objects.iterdir()],["race_linux.syso"])
    def test_sha256_and_npm_sha512_bind_actual_upstream_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "input"
            path.write_bytes(b"verified upstream")
            module.verify_input(path, {"sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
            module.verify_input(path, {"integrity": "sha512-" + base64.b64encode(hashlib.sha512(path.read_bytes()).digest()).decode()})
            for row in ({}, {"sha256": "0" * 64}, {"integrity": "sha1-unsafe"}):
                with self.assertRaises(ValueError): module.verify_input(path,row)

    def test_archive_rejects_traversal_devices_and_escaping_links(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for index, (name, kind, link) in enumerate([
                ("../escape", tarfile.REGTYPE, ""), ("/absolute", tarfile.REGTYPE, ""),
                ("device", tarfile.CHRTYPE, ""), ("link", tarfile.SYMTYPE, "../../etc/passwd")]):
                path = root / f"{index}.tar"
                with tarfile.open(path,"w") as archive:
                    member = tarfile.TarInfo(name)
                    member.type = kind
                    member.linkname = link
                    archive.addfile(member)
                with self.assertRaises(ValueError): module.extract(path,root / f"out{index}")

    def test_safe_archive_links_are_deferred_until_plain_files_exist(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with tarfile.open(root / "input.tar","w") as archive:
                link = tarfile.TarInfo("package/bin/node-alias")
                link.type,link.linkname=tarfile.SYMTYPE,"node"
                archive.addfile(link)
                member = tarfile.TarInfo("package/bin/node")
                member.size,member.mode=4,0o755
                archive.addfile(member,io.BytesIO(b"node"))
            module.extract(root / "input.tar",root / "out")
            self.assertEqual((root / "out/package/bin/node-alias").read_bytes(),b"node")
            self.assertTrue((root / "out/package/bin/node").stat().st_mode & 0o111)


if __name__ == "__main__": unittest.main()
