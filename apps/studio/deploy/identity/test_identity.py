#!/usr/bin/env python3
"""Pure and mocked provisioning checks; never creates live credentials or services."""
import argparse
import importlib.util
import io
import json
import os
import subprocess
import sys
import tarfile
import hashlib
from pathlib import Path
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch


def module(name, file):
    spec=importlib.util.spec_from_file_location(name,Path(__file__).with_name(file))
    value=importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value

boot=module("identity_run","run.py")
builder=module("identity_build","build-native.py")
launcher=module("identity_launch","launch-studio.py")
assembler=module("identity_assemble","assemble-native.py")
authorization=module("identity_authorization","authorization.py")


class IdentitySigningKeys(unittest.TestCase):
    def test_new_installation_creates_rsa4096_and_reuses_pending_key(self):
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp)
            calls = []

            def request(path, data, method):
                calls.append((path.rsplit("/", 1)[1], data))
                if path.endswith("ListWebKeys"):
                    return {"webKeys": [{"state": "STATE_ACTIVE", "rsa": {"bits": "RSA_BITS_2048"}}]}
                if path.endswith("CreateWebKey"):
                    return {"id": "new-signing-key"}
                raise RuntimeError("temporary activation failure")

            for _ in range(2):
                with self.assertRaisesRegex(RuntimeError, "temporary activation failure"):
                    authorization.signing_key(state, request, lambda path, text: path.write_text(text), lambda path: None)
            creates = [data for operation, data in calls if operation == "CreateWebKey"]
            self.assertEqual(creates, [{"rsa": {"bits": "RSA_BITS_4096", "hasher": "RSA_HASHER_SHA256"}}])
            activations = [data for operation, data in calls if operation == "ActivateWebKey"]
            self.assertEqual(activations, [{"id": "new-signing-key"}] * 2)

    def test_new_installation_preserves_an_active_strong_key(self):
        for key in ({"rsa": {"bits": "RSA_BITS_3072"}}, {"rsa": {"bits": "RSA_BITS_4096"}},
                    {"rsa": {"bits": 3}}, {"ecdsa": {"curve": "ECDSA_CURVE_P384"}},
                    {"ecdsa": {"curve": "ECDSA_CURVE_P512"}}):
            with self.subTest(key=key), tempfile.TemporaryDirectory() as temp:
                def request(path, data, method):
                    self.assertTrue(path.endswith("ListWebKeys"))
                    return {"webKeys": [{"state": "STATE_ACTIVE", **key}]}
                authorization.signing_key(Path(temp), request, lambda *_: self.fail("changed strong key state"), lambda _: None)

    def test_new_installation_never_reactivates_a_legacy_pending_ed25519_key(self):
        with tempfile.TemporaryDirectory() as temp:
            state=Path(temp);legacy=state / "ed25519-key.json";legacy.write_text('{"id":"old-ed25519"}')
            calls=[]
            def request(path, data, method):
                calls.append((path.rsplit("/", 1)[1], data))
                if path.endswith("ListWebKeys"):
                    return {"webKeys": [{"id":"old-ed25519", "state":"STATE_ACTIVE", "ed25519":{}}]}
                return {"id":"new-rsa4096"}
            authorization.signing_key(state, request, lambda path,text:path.write_text(text), lambda _:None)
            self.assertEqual(calls[1], ("CreateWebKey", {"rsa":{"bits":"RSA_BITS_4096","hasher":"RSA_HASHER_SHA256"}}))
            self.assertEqual(calls[2], ("ActivateWebKey", {"id":"new-rsa4096"}))
            self.assertEqual(json.loads(legacy.read_text()), {"id":"old-ed25519"})
            self.assertEqual(json.loads((state / "signing-key.json").read_text()), {"id":"new-rsa4096"})

    def test_existing_installation_never_changes_its_active_key(self):
        for key in ({"ed25519": {}}, {"rsa": {"bits": "RSA_BITS_4096"}},
                    {"ecdsa": {"curve": "ECDSA_CURVE_P384"}}):
            with self.subTest(key=key), tempfile.TemporaryDirectory() as temp:
                state = Path(temp)
                (state / "installation.json").write_text("{}")

                def request(path, data, method):
                    self.assertTrue(path.endswith("ListWebKeys"))
                    return {"webKeys": [{"state": "STATE_ACTIVE", **key}]}

                authorization.signing_key(state, request, lambda *_: self.fail("changed key state"), lambda _: None)

    def test_existing_installation_without_active_key_needs_explicit_repair(self):
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp)
            (state / "installation.json").write_text("{}")
            with self.assertRaisesRegex(RuntimeError, "no active signing key"):
                authorization.signing_key(state, lambda *_: {"webKeys": []},
                                          lambda *_: self.fail("changed key state"), lambda _: None)


class IdentityInstaller(unittest.TestCase):
    def test_native_postgres_uses_its_own_bundled_client_library(self):
        args = argparse.Namespace(native_binary=True,
                                  postgres_admin_service_file=Path('/private/postgres.service'),
                                  psql=Path('/payload/postgres/bin/psql'))
        result = subprocess.CompletedProcess([], 0, stdout=b'1\n', stderr=b'')
        with patch.object(boot, 'private_file'), patch.object(boot.subprocess, 'run', return_value=result) as run, \
                patch.dict(boot.os.environ, {'LD_LIBRARY_PATH': '/payload/identity/lib'}):
            self.assertEqual(boot.postgres(args, 'SELECT 1'), '1')
        self.assertEqual(run.call_args.kwargs['env']['LD_LIBRARY_PATH'],
                         '/payload/postgres/lib:/payload/identity/lib')

    def test_password_policy_reconciles_and_is_idempotent(self):
        with patch.object(boot, "json_request", return_value={"policy": {"minLength": 8, "hasUppercase": True, "hasLowercase": True, "hasNumber": True, "hasSymbol": True}}) as request:
            boot.reconcile_password_policy("http://localhost", "token")
            self.assertEqual(request.call_args_list[-1].args, ("http://localhost", "/admin/v1/policies/password/complexity", "token", boot.PASSWORD_POLICY, "PUT"))
        with patch.object(boot, "json_request", return_value={"policy": {**boot.PASSWORD_POLICY, "minLength": 12}}) as request:
            boot.reconcile_password_policy("http://localhost", "token")
            self.assertEqual(request.call_count, 1)
        with patch.object(boot, "json_request", return_value={"policy": {"minLength": "12", "isDefault": True}}) as request:
            boot.reconcile_password_policy("http://localhost", "token")
            self.assertEqual(request.call_count, 1)

    def test_plan_creates_nothing_and_starts_nothing(self):
        with tempfile.TemporaryDirectory() as temp:
            state=Path(temp)/"absent"
            args=["run.py","--state-dir",str(state),"--postgres-container","fixture-pg","--studio-origin","http://localhost:18880"]
            settings={"SYSTEM_DEV_ZITADEL_REPOSITORY":"registry.example/identity/zitadel"}
            with patch("sys.argv",args), patch.dict(os.environ,settings), patch.object(boot,"run",side_effect=AssertionError("plan executed a command")), redirect_stdout(io.StringIO()) as output:
                boot.main()
            planned=json.loads(output.getvalue())
            self.assertEqual(planned["status"],"planned")
            self.assertEqual(planned["image"],"registry.example/identity/zitadel@"+boot.IMAGE_DIGEST)
            self.assertFalse(state.exists())
            with patch("sys.argv",args), patch.dict(os.environ,{"SYSTEM_DEV_ZITADEL_REPOSITORY":""}), patch.object(boot,"run",side_effect=AssertionError("plan executed a command")), redirect_stdout(io.StringIO()) as output:
                boot.main()
            self.assertEqual(json.loads(output.getvalue())["image"],boot.DEFAULT_IMAGE_REPOSITORY+"@"+boot.IMAGE_DIGEST)
            with patch("sys.argv",args), patch.dict(os.environ,{"SYSTEM_DEV_ZITADEL_REPOSITORY":"Not A Repository"}), patch.object(boot,"run",side_effect=AssertionError("plan executed a command")):
                with self.assertRaisesRegex(ValueError,"SYSTEM_DEV_ZITADEL_REPOSITORY"):
                    boot.main()

    def test_canonical_origins(self):
        for origin in ("http://localhost:18881","https://identity.example","http://[::1]:18881"):
            boot.canonical_origin(origin)
        for origin in ("http://identity.example","https://identity.example/","https://u:p@identity.example","https://identity.example:443","https://identity.example?token=bad"):
            with self.assertRaises(ValueError): boot.canonical_origin(origin)

    def test_native_services_reach_a_public_issuer_on_its_loopback_listener(self):
        public=boot.canonical_origin("https://workspace.example")
        local=boot.canonical_origin("http://localhost:17314")
        self.assertEqual(boot.service_transport_origin(True,public,17314),"http://127.0.0.1:17314")
        # A loopback issuer is already direct; a container installation keeps the issuer address.
        self.assertIsNone(boot.service_transport_origin(True,local,17314))
        self.assertIsNone(boot.service_transport_origin(False,public,17314))

    def test_service_identity_files_name_the_transport_origin_only_when_given(self):
        def request(path,data=None,method=None):
            if path.endswith("/apps/_search"): return {"result":[]}
            if "/apps/" in path: return {"appId":"app","clientId":"client","clientSecret":"fixture"}
            if path=="/v2/users/new": return {}
            if path.endswith("/secret"): return {"clientSecret":"fixture"}
            subject=path.rsplit("/",1)[1]
            return {"user":{"userId":subject,"details":{"resourceOwner":"org"},"machine":{},
                            "state":"USER_STATE_ACTIVE","preferredLoginName":"login-"+subject}}
        issuer="https://workspace.example"
        roles=("studio","runtime","sandbox-owner","network-policy")
        for origin in ("http://127.0.0.1:17314",None):
            with self.subTest(origin=origin), tempfile.TemporaryDirectory() as temp:
                state=Path(temp)
                authorization.reconcile(state,issuer,"org","project",request,
                                        lambda path,text: path.write_text(text),lambda path: None,
                                        transport_origin=origin)
                for role in roles:
                    value=json.loads((state/f"{role}-identity.json").read_text())
                    # Every service still verifies the public issuer, whatever the route.
                    self.assertEqual(value["issuer"],issuer)
                    self.assertEqual(value.get("issuer_transport_origin"),origin)
                    self.assertEqual("issuer_transport_origin" in value,origin is not None)

    def test_private_state_rejects_links_permissions_and_preserves_bytes(self):
        with tempfile.TemporaryDirectory() as temp:
            path=Path(temp)/"fixture"
            path.write_text("synthetic-fixture")
            path.chmod(0o644)
            with self.assertRaises(ValueError): boot.private_write(path,"changed")
            self.assertEqual(path.read_text(),"synthetic-fixture")
            path.chmod(0o600)
            linked=Path(temp)/"linked"
            os.link(path,linked)
            with self.assertRaises(ValueError): boot.private_file(path)
            linked.unlink()
            linked.symlink_to(path)
            with self.assertRaises(ValueError): boot.private_write(linked,"changed")
            self.assertEqual(path.read_text(),"synthetic-fixture")

    def test_native_patch_is_exact_idempotent_and_refuses_upstream_drift(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp)
            file=root/"cmd/start/start.go"
            file.parent.mkdir(parents=True)
            file.write_text(builder.BEFORE)
            builder.patch_listener(root)
            self.assertEqual(file.read_text(),builder.AFTER)
            builder.patch_listener(root)
            file.write_text("unexpected upstream source")
            with self.assertRaises(ValueError): builder.patch_listener(root)

    def test_shared_port_patch_is_exact_idempotent_and_refuses_upstream_drift(self):
        def upstream(root):
            for relative,text in [(builder.SHARED_PORT_FILE,builder.SHARED_PORT_BEFORE),("cmd/start/start.go","\t\t\terrCh <- http1Server.Serve(lis)\n\t\t}\n\t}()\n"),
                                  ("internal/api/grpc/server/gateway.go","".join(before for file,before,_ in builder.SELF_EDITS if file.endswith("gateway.go")))]:
                (root/relative).parent.mkdir(parents=True,exist_ok=True);(root/relative).write_text(text)
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp);upstream(root)
            builder.patch_shared_port(root)
            patched={relative:(root/relative).read_text() for relative in (builder.SHARED_PORT_FILE,builder.SELF_FILE,"cmd/start/start.go","internal/api/grpc/server/gateway.go")}
            # The listener is the integration build's; the gateway dials its own process, which serves that listener too.
            self.assertEqual(patched[builder.SHARED_PORT_FILE],builder.SHARED_PORT_AFTER);self.assertIn("unix.SO_REUSEPORT, 1",patched[builder.SHARED_PORT_FILE])
            self.assertIn("bufconn.Listen",patched[builder.SELF_FILE])
            self.assertIn("http1Server.Serve(net.Self)",patched["cmd/start/start.go"])
            self.assertIn("zitadel_net.Self.DialContext(ctx)",patched["internal/api/grpc/server/gateway.go"])
            builder.patch_shared_port(root)
            self.assertEqual({relative:(root/relative).read_text() for relative in patched},patched)
            self.assertEqual(len(builder.shared_port_patch_sha256()),64)
        for drift in (builder.SHARED_PORT_FILE,"cmd/start/start.go","internal/api/grpc/server/gateway.go"):
            with self.subTest(drift=drift), tempfile.TemporaryDirectory() as temp:
                root=Path(temp);upstream(root);(root/drift).write_text("unexpected upstream source")
                with self.assertRaises(ValueError): builder.patch_shared_port(root)

    def test_each_foreground_launcher_owns_the_process_it_starts(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp)
            binary=root/"bin/zitadel";binary.parent.mkdir();binary.write_bytes(b"fixture-native-binary");binary.chmod(0o700)
            fingerprint=hashlib.sha256(binary.read_bytes()).hexdigest()
            (root/"identity-build.json").write_text(json.dumps({"binarySha256":fingerprint,"loopbackOnly":True,"upstreamCommit":boot.REVISION}))
            # The serving launcher's process is live and recorded, with the same or another build.
            for recorded in (fingerprint,"0"*64):
                with self.subTest(recorded=recorded):
                    boot.private_write(root/"native-process.json",json.dumps({"pid":7,"signature":"serving","sha256":recorded,"binary":str(binary)}))
                    with patch.object(boot.subprocess,"Popen") as start, patch.object(boot,"process_identity",side_effect=lambda pid:"serving" if pid==7 else "beside"):
                        start.return_value.pid=8
                        owned=boot.native_start(argparse.Namespace(native_binary=binary,foreground=True),root,{"ZITADEL_EXTERNALSECURE":"false"},True)
                    start.assert_called_once()
                    # Its lifecycle owner stops the launcher's process group, so the server joins it.
                    self.assertFalse(start.call_args.kwargs["start_new_session"])
                    self.assertEqual((owned["pid"],owned["signature"]),(8,"beside"))
                    self.assertEqual(json.loads((root/"native-process.json").read_text())["pid"],7)
            # A one-off launch still reuses the recorded process of its own build.
            boot.private_write(root/"native-process.json",json.dumps({"pid":7,"signature":"serving","sha256":fingerprint,"binary":str(binary)}))
            with patch.object(boot.subprocess,"Popen",side_effect=AssertionError("started a second process")), patch.object(boot,"process_identity",return_value="serving"):
                self.assertEqual(boot.native_start(argparse.Namespace(native_binary=binary),root,{"ZITADEL_EXTERNALSECURE":"false"},True)["pid"],7)

    def test_private_write_replaces_the_file_whole(self):
        with tempfile.TemporaryDirectory() as temp:
            path=Path(temp)/"backend.json"
            boot.private_write(path,"first")
            before=path.stat().st_ino
            boot.private_write(path,"second")
            self.assertEqual(path.read_text(),"second")
            self.assertNotEqual(path.stat().st_ino,before)
            self.assertEqual(path.stat().st_mode & 0o777,0o600)
            self.assertEqual(sorted(p.name for p in Path(temp).iterdir()),["backend.json"])

    def test_stock_native_binary_is_rejected_before_process_start(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp)
            binary=root/"bin/zitadel"
            binary.parent.mkdir()
            binary.write_text("synthetic-executable")
            binary.chmod(0o700)
            (root/"identity-build.json").write_text(json.dumps({"loopbackOnly":False}))
            args=argparse.Namespace(native_binary=binary)
            with patch.object(boot.subprocess,"Popen",side_effect=AssertionError("stock native process started")):
                with self.assertRaises(ValueError): boot.native_start(args,root,{},False)

    def test_native_https_uses_external_tls_without_enabling_listener_tls(self):
        for secure, mode in [("true", "external"), ("false", "disabled")]:
            with self.subTest(secure=secure), tempfile.TemporaryDirectory() as temp:
                root=Path(temp)
                binary=root/"bin/zitadel";binary.parent.mkdir();binary.write_bytes(b"fixture-native-binary");binary.chmod(0o700)
                (root/"identity-build.json").write_text(json.dumps({"binarySha256":hashlib.sha256(binary.read_bytes()).hexdigest(),"loopbackOnly":True,"upstreamCommit":boot.REVISION}))
                with patch.object(boot.subprocess,"Popen") as start, patch.object(boot,"process_identity",return_value="fixture-process"):
                    start.return_value.pid=123
                    boot.native_start(argparse.Namespace(native_binary=binary),root,{"ZITADEL_EXTERNALSECURE":secure},False)
                command=start.call_args.args[0]
                self.assertEqual(command[-2:],["--tlsMode",mode])
                self.assertEqual(start.call_args.kwargs["env"]["ZITADEL_EXTERNALSECURE"],secure)
                self.assertTrue(start.call_args.kwargs["start_new_session"])

    def test_native_catalog_hook_starts_identity_before_studio_and_loads_private_config(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp)
            binary=root/"bin/zitadel";binary.parent.mkdir();binary.write_bytes(b"synthetic-archive-binary")
            receipt=root/"identity-build.json";receipt.write_text(json.dumps({"upstreamCommit":boot.REVISION,"loopbackOnly":True,"binarySha256":hashlib.sha256(binary.read_bytes()).hexdigest(),"platform":{"os":"darwin","architecture":"arm64"}}))
            runner=root/"bin/run.py";runner.write_text("# synthetic archive launcher")
            pin=root/"bin/identity-pin.json";pin.write_text(json.dumps({"version":boot.VERSION,"revision":boot.REVISION}))
            catalog={"profile":{"artifacts":{"studio":{"platform":{"os":"darwin","architecture":"arm64"}}},"services":{"postgres":{},"studio":{"artifact":"studio","environment":{}}}},"order":["postgres","studio"]}
            # An archive without the pin its launcher reads, or naming another build, is refused.
            for files,message in (((binary,receipt,runner),"lacks the identity pin"),((binary,receipt,runner,pin),None)):
                archive=root/"identity.tar.gz";archive.unlink(missing_ok=True)
                with tarfile.open(archive,"w:gz") as output:
                    for path in files: output.add(path,arcname=str(path.relative_to(root)))
                if message:
                    with self.assertRaisesRegex(ValueError,message): assembler.assemble(catalog,archive,"http://localhost:18880",18883)
            pin.write_text(json.dumps({"version":boot.VERSION,"revision":"0"*40}))
            other=root/"other.tar.gz"
            with tarfile.open(other,"w:gz") as output:
                for path in (binary,receipt,runner,pin): output.add(path,arcname=str(path.relative_to(root)))
            with self.assertRaisesRegex(ValueError,"another build"): assembler.assemble(catalog,other,"http://localhost:18880",18883)
            value=assembler.assemble(catalog,archive,"http://localhost:18880",18883)
            self.assertEqual(value["order"],["postgres","identity","studio"])
            self.assertIn("--foreground",value["profile"]["services"]["identity"]["arguments"])
            arguments=value["profile"]["services"]["identity"]["arguments"]
            self.assertEqual(arguments[arguments.index("--studio-origin")+1],
                             "{config:studio.STUDIO_PUBLIC_ORIGIN}")
            self.assertIn("SYSTEM_IDENTITY_CONFIG_FILE",value["profile"]["services"]["studio"]["environment"])
            config=root/"backend.json"
            config.write_text(json.dumps({"STUDIO_ZITADEL_API_URL":"http://127.0.0.1:18883","STUDIO_OIDC_ISSUER":"http://localhost:18883","STUDIO_OIDC_CLIENT_ID":"fixture-client","STUDIO_ZITADEL_ORG_ID":"fixture-org","STUDIO_IDENTITY_MODE":"local","STUDIO_ZITADEL_SERVICE_KEY_FILE":str(root/"fixture-key")}));config.chmod(0o600)
            program=root/"original.py";program.write_text('import os,sys,json; print(json.dumps({"client":os.environ["STUDIO_OIDC_CLIENT_ID"],"arguments":sys.argv[1:],"cwd":os.getcwd(),"retained":os.environ["EXISTING_SETTING"]}))')
            result=subprocess.check_output([sys.executable,"-I",str(Path(__file__).with_name("launch-studio.py")),sys.executable,str(program),"--existing-argument","value"],env=os.environ|{"SYSTEM_IDENTITY_CONFIG_FILE":str(config),"EXISTING_SETTING":"retained"},cwd=root,text=True)
            observed=json.loads(result)
            self.assertEqual(observed,{"client":"fixture-client","arguments":["--existing-argument","value"],"cwd":str(root.resolve()),"retained":"retained"})
            config.chmod(0o644)
            with self.assertRaises(ValueError): launcher.load(config)

    def test_the_launcher_names_the_identity_log_beside_the_configuration(self):
        with tempfile.TemporaryDirectory() as temp:
            path=Path(temp)/"state/config/studio-identity/backend.json"
            path.parent.mkdir(parents=True)
            with patch.dict(os.environ,{"SYSTEM_IDENTITY_CONFIG_FILE":str(path)}), patch.object(launcher.time,"monotonic",side_effect=[0.0,10**9]):
                with self.assertRaises(ValueError) as raised: launcher.main()
            self.assertIn(f"see {path.parent}/identity.log",str(raised.exception))

    def test_linux_native_origins_follow_host_config_and_preserve_explicit_https(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp)
            archive=root/"identity.tar.gz"
            binary=b"synthetic-identity"
            receipt={"upstreamCommit":boot.REVISION,"loopbackOnly":True,
                     "binarySha256":hashlib.sha256(binary).hexdigest(),
                     "platform":{"os":"linux","architecture":"amd64"}}
            with tarfile.open(archive,"w:gz") as output:
                for name,data in {"bin/zitadel":binary,"bin/run.py":b"# launcher\n",
                                  "bin/identity-pin.json":json.dumps({"version":boot.VERSION,"revision":boot.REVISION}).encode(),
                                  "identity-build.json":json.dumps(receipt).encode()}.items():
                    info=tarfile.TarInfo(name);info.size=len(data)
                    output.addfile(info,io.BytesIO(data))
            catalog={"profile":{"artifacts":{"studio":{"platform":{"os":"linux","architecture":"x86_64"}}},
                      "services":{"postgres":{},"studio":{"artifact":"studio","environment":{}}}},
                     "order":["postgres","studio"]}
            for origin,expected in [("http://127.0.0.1:17410","{config:studio.STUDIO_PUBLIC_ORIGIN}"),
                                    ("https://workspace.example","https://workspace.example")]:
                with self.subTest(origin=origin):
                    value=assembler.assemble(catalog,archive,origin,17481)
                    args=value["profile"]["services"]["identity"]["arguments"]
                    self.assertEqual(args[args.index("--studio-origin")+1],expected)
                    self.assertEqual(args[args.index("--issuer")+1],
                                     "http://localhost:{port:identity/http}" if origin.startswith("http:") else origin)
            self.assertEqual(catalog["order"],["postgres","studio"])

    def test_cross_build_keeps_generators_on_host_and_targets_only_final_compiler(self):
        host,target,system,architecture=builder.build_environments({"GOOS":"linux","GOARCH":"amd64","GOCACHE":"/synthetic/cache"},"darwin","arm64")
        self.assertNotIn("GOOS",host)
        self.assertNotIn("GOARCH",host)
        self.assertEqual((system,architecture),("linux","amd64"))
        self.assertEqual(target["GOOS"],"linux")
        self.assertEqual(target["GOARCH"],"amd64")
        self.assertEqual(target["CGO_ENABLED"],"0")
        self.assertEqual(host["GOCACHE"],target["GOCACHE"])


if __name__ == "__main__": unittest.main()
