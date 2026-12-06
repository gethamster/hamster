#!/usr/bin/env python3
"""Portable release producer integrity tests; fixtures never qualify a runtime."""
import copy
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout, redirect_stderr
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("portable_native_release", Path(__file__).with_name("portable-native-release.py"))
producer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(producer)
SERVICES = ["admission", "agent", "clickhouse", "clickstack", "clickstack-api", "mongodb", "postgres", "releases", "rustfs", "signals", "identity", "studio", "walgit"]


def catalog():
    artifacts = {name: {"archive": f"{name}.tar.gz", "sha256": hashlib.sha256(name.encode()).hexdigest(), "bytes": len(name), "sourceCommit": "a" * 40, "platform": {"os": "darwin", "architecture": "arm64"}} for name in SERVICES}
    artifacts["postgresql"] = artifacts.pop("postgres")
    artifacts["zitadel"] = artifacts.pop("identity")
    services = {name: {"artifact": "postgresql" if name == "postgres" else "zitadel" if name == "identity" else name, "executable": "bin/service", "arguments": [], "environment": {}} for name in SERVICES}
    return {"schemaVersion": 1, "completeSystem": True, "profile": {"schemaVersion": 1, "name": "system-native", "artifacts": artifacts, "services": services}, "order": SERVICES.copy(), "files": [], "initialise": [], "readiness": {"identity":{"http":"http://127.0.0.1:17881/debug/ready"}}, "applications": {"manifest": {"applications": {"agent": {"local": {"sourceRevision": "source:original-owner"}}}}}}


def linux_baseline():
    return {'schema_version':1,'generation':1,'release_id':'old','system_version':'1',
            'platform':'linux-x86_64','artifacts':{},
            'catalog':{'uri':'gs://system-test-system-artifacts/releases/old/catalog.json'},
            'image':{'self_link':'https://www.googleapis.com/compute/v1/projects/system-test/global/images/system-native-qualified',
                     'minimum_machine_type':'e2-small','boot_disk_gib':20,'data_disk_gib':10}}


def build(value=None, **extra):
    options = dict(scope="local", release_id="v0.1.13", generation=1, system_version="0.1.13", artifact_overrides={name: {"kind": "application"} for name in ["admission", "clickstack-api"]})
    options.update(extra)
    if extra.get('platform') == 'linux-x86_64':
        options.setdefault('native_baseline', linux_baseline())
        if 'generation' not in extra:
            options['generation'] = 2
    return producer.build_payload(catalog() if value is None else value, **options)


class ProducerTests(unittest.TestCase):
    def test_dropped_discovery_run_components_cannot_be_published(self):
        value = catalog()
        value["profile"]["artifacts"]["horde"] = copy.deepcopy(value["profile"]["artifacts"]["walgit"])
        value["profile"]["artifacts"]["horde"]["archive"] = "horde.tar.gz"
        value["profile"]["services"]["horde"] = {"artifact": "horde", "executable": "bin/horde", "arguments": []}
        value["order"].append("horde")
        with self.assertRaisesRegex(ValueError, "dropped Discovery/Run"):
            build(value)

    def test_signed_native_metadata_rejects_unresolved_port_configuration(self):
        value = catalog()
        value["files"] = [{"path": "config/retained.json", "content": "{port:missing/http}"}]
        with self.assertRaisesRegex(ValueError, "port reference"):
            build(value)

    def test_linux_platform_preserves_full_catalog_and_signs_exact_payload(self):
        value = catalog()
        for artifact in value['profile']['artifacts'].values():
            artifact['platform'] = {'os': 'linux', 'architecture': 'x86_64'}
        before = copy.deepcopy(value)
        payload = build(value, platform='linux-x86_64')
        self.assertEqual(value, before)
        self.assertEqual(set(payload['artifacts']), set(value['profile']['artifacts']))
        self.assertEqual(payload['platform'], 'linux-x86_64')
        self.assertEqual(payload['image'], linux_baseline()['image'])
        self.assertTrue(payload['artifacts']['agent']['uri'].startswith('gs://system-test-system-artifacts/releases/'))
        self.assertTrue(payload['catalog']['uri'].endswith('system-native-local-linux-x86_64.json'))
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            key, public, signature = root/'key.pem', root/'public.pem', root/'signature.der'
            subprocess.run(['openssl','ecparam','-name','prime256v1','-genkey','-noout','-out',str(key)],check=True,capture_output=True)
            subprocess.run(['openssl','pkey','-in',str(key),'-pubout','-out',str(public)],check=True,capture_output=True)
            producer.write_release(root/'release',value,payload,scope='local',platform='linux-x86_64')
            source = root/'release/system-update-local-linux-x86_64.payload.json'
            subprocess.run(['openssl','dgst','-sha256','-sign',str(key),'-out',str(signature),str(source)],check=True,capture_output=True)
            producer.write_release(root/'release',value,payload,scope='local',platform='linux-x86_64',
                signature=signature,public_key=public,key_id='system-releases-v1')
            self.assertTrue((root/'release/system-update-local-linux-x86_64.json').is_file())
            self.assertFalse((root/'release/system-update-local-darwin-arm64.json').exists())
            with self.assertRaisesRegex(ValueError,'platform'):
                producer.write_release(root/'wrong',value,payload,scope='local')
            self.assertFalse((root/'wrong').exists())

    def test_r2_origin_rebinds_only_locations_and_preserves_signed_identities(self):
        value = catalog()
        for artifact in value['profile']['artifacts'].values():
            artifact['platform'] = {'os': 'linux', 'architecture': 'x86_64'}
        before = build(value, platform='linux-x86_64')
        saved = copy.deepcopy(before)
        after = build(value, platform='linux-x86_64', generation=3, native_baseline=before,
                      release_origin='https://downloads.example.test')
        self.assertEqual(before, saved)
        self.assertTrue(after['catalog']['uri'].startswith('https://downloads.example.test/releases/'))
        for name, pin in before['artifacts'].items():
            self.assertEqual({k: v for k, v in after['artifacts'][name].items() if k != 'uri'},
                             {k: v for k, v in pin.items() if k != 'uri'})
            self.assertTrue(after['artifacts'][name]['uri'].startswith('https://downloads.example.test/releases/'))
        mac_before = build()
        mac_after = build(generation=2, native_baseline=mac_before,
                          release_origin='https://downloads.example.test')
        for name, pin in mac_before['artifacts'].items():
            self.assertEqual(mac_after['artifacts'][name]['sha256'], pin['sha256'])
            self.assertIn('/releases/v0.1.13/', mac_after['artifacts'][name]['uri'])
        with self.assertRaisesRegex(ValueError, 'HTTPS origin'):
            build(value, platform='linux-x86_64', release_origin='http://downloads.example.test')

    def test_linux_rejects_mixed_platform_missing_services_and_unknown_platform(self):
        value = catalog()
        for artifact in value['profile']['artifacts'].values():
            artifact['platform'] = {'os': 'linux', 'architecture': 'x86_64'}
        with self.assertRaisesRegex(ValueError,'platform'):
            build(value)
        mixed = copy.deepcopy(value)
        mixed['profile']['artifacts']['studio']['platform'] = {'os':'darwin','architecture':'arm64'}
        with self.assertRaisesRegex(ValueError,'platform'):
            build(mixed,platform='linux-x86_64')
        partial = copy.deepcopy(value)
        del partial['profile']['services']['identity']
        with self.assertRaises(ValueError):
            build(partial,platform='linux-x86_64')
        with self.assertRaisesRegex(ValueError,'platform'):
            build(value,platform='linux-arm64')
        with self.assertRaisesRegex(ValueError,'baseline'):
            build(value,platform='linux-x86_64',native_baseline=None)

    def test_linux_reuses_only_exact_signed_baseline_artifact_pins(self):
        value = catalog()
        for artifact in value['profile']['artifacts'].values():
            artifact['platform'] = {'os':'linux','architecture':'x86_64'}
        before = build(value,platform='linux-x86_64')
        after = build(value,platform='linux-x86_64',generation=3,native_baseline=before,release_id='v-next')
        self.assertEqual(after['artifacts'],before['artifacts'])
        self.assertEqual(after['image'],before['image'])
        value['profile']['artifacts']['studio']['sha256'] = 'b'*64
        after = build(value,platform='linux-x86_64',generation=3,native_baseline=before,release_id='v-next')
        self.assertIn('/v-next/',after['artifacts']['studio']['uri'])
        self.assertEqual(after['artifacts']['agent'],before['artifacts']['agent'])
        for arguments in ({'asset_release':'manual'}, {'generation':2}):
            with self.assertRaises(ValueError):
                build(value,platform='linux-x86_64',native_baseline=before,**arguments)

    def test_mac_baseline_keeps_unchanged_pins_exactly(self):
        value = catalog()
        before = build(value, release_id='v-old')
        before['catalog']['uri'] = 'https://github.com/gethamster/oss-system/releases/download/v-old/system-native-local-darwin-arm64.json'
        # Signed pins carry their own history: legacy repository, release tag, version and kind.
        before['artifacts']['agent'].update(uri='https://github.com/gethamster/system/releases/download/v-agent/agent-renamed.tar.gz', version='a' * 40)
        before['artifacts']['legacy'] = {'kind': 'dependency', 'version': '1.0', 'source_commit': 'a' * 40,
            'uri': 'https://github.com/gethamster/system/releases/download/v-dep/legacy.tar.gz',
            'sha256': hashlib.sha256(b'legacy').hexdigest(), 'bytes': 6}
        value['profile']['artifacts']['legacy'] = {'archive': 'legacy.tar.gz', 'sha256': hashlib.sha256(b'legacy').hexdigest(),
            'bytes': 6, 'sourceCommit': 'a' * 40, 'platform': {'os': 'darwin', 'architecture': 'arm64'}}
        value['profile']['artifacts']['studio'].update(archive='studio-new.tar.gz', sha256='b' * 64, sourceCommit='b' * 40)
        after = build(value, release_id='v-next', generation=2, native_baseline=before, artifact_overrides={'studio': {'version': 'b' * 40}})
        for name, pin in before['artifacts'].items():
            if name != 'studio':
                self.assertEqual(after['artifacts'][name], pin)
        self.assertEqual(after['artifacts']['studio']['uri'], 'https://github.com/gethamster/oss-system/releases/download/v-next/studio-new.tar.gz')
        self.assertEqual(after['catalog']['uri'], 'https://github.com/gethamster/oss-system/releases/download/v-next/system-native-local-darwin-arm64.json')
        self.assertNotIn('image', after)
        for arguments in ({'generation': 1}, {'asset_release': 'manual'}, {'artifact_overrides': {'agent': {'version': 'other'}}},
                          {'artifact_overrides': {'studio': {'release': 'manual'}}}):
            with self.assertRaises(ValueError):
                build(value, **{'release_id': 'v-next', 'generation': 2, 'native_baseline': before, **arguments})
        with self.assertRaisesRegex(ValueError, 'baseline platform'):
            build(value, release_id='v-next', generation=2, native_baseline={**before, 'image': {'self_link': 'x'}})

    def test_mac_baseline_requires_a_verified_canonical_signature(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            key, pub = root / 'key.pem', root / 'public.pem'
            subprocess.run(['openssl', 'ecparam', '-name', 'prime256v1', '-genkey', '-noout', '-out', str(key)], check=True, capture_output=True)
            subprocess.run(['openssl', 'pkey', '-in', str(key), '-pubout', '-out', str(pub)], check=True, capture_output=True)
            payload = build()
            source, signature = root / 'payload.json', root / 'signature.der'
            source.write_bytes(producer.encode(payload))
            subprocess.run(['openssl', 'dgst', '-sha256', '-sign', str(key), '-out', str(signature), str(source)], check=True, capture_output=True)
            envelope = root / 'envelope.json'
            envelope.write_bytes(producer.encode(producer.signed_envelope(payload, signature, pub, 'system-release')))
            self.assertEqual(producer.verified_darwin_baseline(envelope, pub), payload)
            tampered = json.loads(envelope.read_text())
            tampered['payload'] = producer.base64.b64encode(producer.encode(dict(payload, generation=9))).decode()
            envelope.write_text(json.dumps(tampered))
            with self.assertRaisesRegex(ValueError, 'signature'):
                producer.verified_darwin_baseline(envelope, pub)

    def test_cli_linux_option_generates_platform_specific_filenames(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            value = catalog()
            for artifact in value['profile']['artifacts'].values():
                artifact['platform'] = {'os':'linux','architecture':'x86_64'}
            source = root/'catalog.json'; source.write_text(json.dumps(value))
            overrides = root/'overrides.json'
            overrides.write_text(json.dumps({name:{'kind':'application'} for name in ('admission','clickstack-api')}))
            args = ['portable-native-release.py','--catalog',str(source),'--platform','linux-x86_64',
                    '--release-id','v1','--generation','2','--system-version','1',
                    '--artifact-overrides',str(overrides),'--output',str(root/'release')]
            with patch('sys.argv',args), patch.object(producer, 'verified_native_baseline', return_value=(linux_baseline(), lambda _:None)),redirect_stdout(io.StringIO()):
                producer.main()
            self.assertTrue((root/'release/system-native-local-linux-x86_64.json').is_file())
            payload = json.loads((root/'release/system-update-local-linux-x86_64.payload.json').read_bytes())
            self.assertEqual(payload['platform'],'linux-x86_64')

    def test_cli_linux_requires_signed_baseline_before_output(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp); source=root/'catalog.json'
            value=catalog()
            for row in value['profile']['artifacts'].values():
                row['platform']={'os':'linux','architecture':'x86_64'}
            source.write_text(json.dumps(value))
            args=['portable-native-release.py','--catalog',str(source),'--platform','linux-x86_64',
                  '--release-id','v1','--generation','2','--system-version','1','--output',str(root/'output')]
            with patch('sys.argv',args),redirect_stderr(io.StringIO()),self.assertRaises(SystemExit):
                producer.main()
            self.assertFalse((root/'output').exists())

    def test_openshell_consumers_are_additive_to_the_complete_product(self):
        value = catalog()
        for name in ('openshell', 'openshell-kata', 'sandbox-access', 'sandbox-preview'):
            value['profile']['artifacts'][name] = dict(value['profile']['artifacts']['studio'], archive=name + '.tar.gz')
            value['profile']['services'][name] = {'artifact': name, 'executable': 'bin/' + name, 'arguments': [], 'environment': {}}
            value['order'].append(name)
        payload = build(value)
        self.assertTrue(set(SERVICES).issubset(value['profile']['services']))
        for name in ('openshell', 'openshell-kata', 'sandbox-access', 'sandbox-preview'):
            self.assertEqual(payload['artifacts'][name]['kind'], 'application')

    def test_preserves_catalog_and_owner_and_does_not_claim_compatibility(self):
        value = catalog()
        before = copy.deepcopy(value)
        payload = build(value)
        self.assertEqual(value, before)
        self.assertEqual(payload["platform"], "darwin-arm64")
        self.assertFalse(payload["compatibility"]["backward_compatible"])
        self.assertEqual(payload["compatibility"]["authored_owner_revision"], "source:original-owner")
        self.assertEqual(payload["catalog"]["sha256"], hashlib.sha256(producer.encode(value)).hexdigest())
        self.assertEqual(payload["artifacts"]["studio"]["version"], "sha256-" + value["profile"]["artifacts"]["studio"]["sha256"])
        self.assertEqual(payload["artifacts"]["postgresql"]["kind"], "dependency")

    def test_explicit_compatibility_and_reused_release_assets(self):
        payload = build(backward_compatible=True, asset_release="v0.1.11", schema_ranges={"registry": {"min": 1, "max": 3}})
        self.assertTrue(payload["compatibility"]["backward_compatible"])
        self.assertEqual(payload["compatibility"]["store_schema_ranges"], {"registry": {"min": 1, "max": 3}})
        self.assertEqual(payload["artifacts"]["studio"]["uri"], "https://github.com/gethamster/system/releases/download/v0.1.11/studio.tar.gz")
        self.assertEqual(payload["catalog"]["uri"], "https://github.com/gethamster/system/releases/download/v0.1.13/system-native-local-darwin-arm64.json")

    def test_unknown_kind_requires_explicit_selection(self):
        with self.assertRaisesRegex(ValueError, "kind"):
            producer.build_payload(catalog(), scope="local", release_id="v0.1.13", generation=1, system_version="0.1.13")

    def test_rejects_missing_services_duplicate_order_wrong_platform_and_invalid_sources(self):
        cases = []
        for path, value in [(('completeSystem',), False), (('schemaVersion',), 2), (('order',), SERVICES + ['studio']), (('profile', 'artifacts', 'studio', 'platform', 'architecture'), 'x86_64'), (('profile', 'artifacts', 'studio', 'sourceCommit'), 'main'), (('profile', 'artifacts', 'studio', 'bytes'), 0), (('profile', 'artifacts', 'studio', 'sha256'), 'x' * 64), (('profile', 'artifacts', 'studio', 'archive'), '../secret'), (('profile', 'services', 'studio', 'artifact'), 'missing')]:
            c = catalog()
            target = c
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = value
            cases.append(c)
        c = catalog()
        c['profile']['services'].pop('studio')
        c['order'].remove('studio')
        cases.append(c)
        c = catalog()
        c['profile']['artifacts']['studio']['archive'] = 'agent.tar.gz'
        cases.append(c)
        for value in cases:
            with self.subTest(value=value), self.assertRaises(ValueError):
                build(value)

    def test_rejects_malicious_release_identifiers_options_and_schema_claims(self):
        for key, bad in [('scope', 'other'), ('release_id', '../tag'), ('generation', 0), ('generation', True), ('system_version', 'bad/version'), ('asset_release', 'tag?download=1'), ('schema_ranges', {'db': {'min': 3, 'max': 1}}), ('artifact_overrides', {'missing': {'kind': 'application'}}), ('artifact_overrides', {'studio': {'kind': 'secret'}})]:
            with self.subTest(key=key, bad=bad), self.assertRaises(ValueError):
                build(**{key: bad})

    def test_checks_actual_archives_and_rejects_links(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            value = catalog()
            for name, artifact in value['profile']['artifacts'].items():
                # postgres was renamed, but the fixture archive still contains postgres.
                (root / artifact['archive']).write_bytes(('postgres' if name == 'postgresql' else 'identity' if name == 'zitadel' else name).encode())
            build(value, artifacts=root)
            (root / 'studio.tar.gz').write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'archive'):
                build(value, artifacts=root)
            (root / 'studio.tar.gz').unlink()
            (root / 'studio.tar.gz').symlink_to(root / 'agent.tar.gz')
            with self.assertRaisesRegex(ValueError, 'regular'):
                build(value, artifacts=root)

    def test_output_is_idempotent_and_never_overwrites_other_bytes(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / 'output'
            value = catalog()
            payload = build(value)
            producer.write_release(root, value, payload, scope='local')
            producer.write_release(root, value, payload, scope='local')
            catalog_path = root / 'system-native-local-darwin-arm64.json'
            self.assertEqual(catalog_path.read_bytes(), producer.encode(value))
            self.assertFalse((root / 'system-update-local-darwin-arm64.json').exists())
            catalog_path.write_bytes(b'unrelated')
            with self.assertRaisesRegex(ValueError, 'existing'):
                producer.write_release(root, value, payload, scope='local')
            self.assertEqual(catalog_path.read_bytes(), b'unrelated')

    def test_signs_only_exact_payload_with_p256_verification(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            key, pub = root / 'key.pem', root / 'public.pem'
            subprocess.run(['openssl', 'ecparam', '-name', 'prime256v1', '-genkey', '-noout', '-out', str(key)], check=True, capture_output=True)
            subprocess.run(['openssl', 'pkey', '-in', str(key), '-pubout', '-out', str(pub)], check=True, capture_output=True)
            value, payload = catalog(), build()
            out = root / 'release'
            producer.write_release(out, value, payload, scope='local')
            source = out / 'system-update-local-darwin-arm64.payload.json'
            signature = root / 'signature.der'
            subprocess.run(['openssl', 'dgst', '-sha256', '-sign', str(key), '-out', str(signature), str(source)], check=True, capture_output=True)
            producer.write_release(out, value, payload, scope='local', signature=signature, public_key=pub, key_id='system-release')
            envelope = json.loads((out / 'system-update-local-darwin-arm64.json').read_text())
            self.assertEqual(envelope['key_id'], 'system-release')
            bad = dict(payload, generation=2)
            with self.assertRaisesRegex(ValueError, 'signature'):
                producer.write_release(root / 'invalid', value, bad, scope='local', signature=signature, public_key=pub)
            self.assertFalse((root / 'invalid').exists())

    def test_p384_and_legacy_trusted_keys_verify_exact_bytes(self):
        import base64
        from release_signatures import verify_signature
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            payload = build()
            source = root / 'payload'
            source.write_bytes(producer.encode(payload))
            keys = []
            signatures = []
            for curve, digest in [('prime256v1', 'sha256'), ('secp384r1', 'sha384')]:
                key, public, signature = (root / (curve + suffix) for suffix in ('.key', '.pem', '.sig'))
                subprocess.run(['openssl', 'ecparam', '-name', curve, '-genkey', '-noout', '-out', str(key)], check=True, capture_output=True)
                subprocess.run(['openssl', 'pkey', '-in', str(key), '-pubout', '-out', str(public)], check=True, capture_output=True)
                subprocess.run(['openssl', 'dgst', '-' + digest, '-sign', str(key), '-out', str(signature), str(source)], check=True, capture_output=True)
                keys.append(public.read_bytes())
                signatures.append(signature)
            bundle = root / 'trusted.pem'
            bundle.write_bytes(b''.join(keys))
            for signature in signatures:
                envelope = producer.signed_envelope(payload, signature, bundle, 'fixture')
                self.assertEqual(base64.b64decode(envelope['signature']), signature.read_bytes())
                with self.assertRaisesRegex(ValueError, 'signature'):
                    verify_signature(source.read_bytes() + b' ', signature.read_bytes(), bundle)
            self.assertGreater(len(base64.b64encode(signatures[1].read_bytes())), 128)
            for trusted in [keys[0], keys[1]]:
                bundle.write_bytes(trusted)
                wrong = signatures[1] if trusted == keys[0] else signatures[0]
                with self.assertRaisesRegex(ValueError, 'signature'):
                    verify_signature(source.read_bytes(), wrong.read_bytes(), bundle)
            unsupported = b'-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=\n-----END PUBLIC KEY-----\n'
            for trusted in [b'', keys[0] * 5, b'junk' + keys[0], keys[0] + unsupported,
                            keys[0] + b'-----BEGIN PUBLIC KEY-----\nbad\n-----END PUBLIC KEY-----']:
                bundle.write_bytes(trusted)
                with self.assertRaises(ValueError):
                    verify_signature(source.read_bytes(), signatures[0].read_bytes(), bundle)

    def test_duplicate_keys_are_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            p = Path(temp) / 'duplicate.json'
            p.write_text('{"scope":1,"scope":2}')
            with self.assertRaisesRegex(ValueError, 'duplicate'):
                producer.load(p)

    def test_cli_reports_unsigned_unqualified_result_and_preserves_asset_identity(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / 'catalog.json'
            source.write_text(json.dumps(catalog()))
            overrides = root / 'overrides.json'
            overrides.write_text(json.dumps({name: {'kind': 'application'} for name in ['admission', 'clickstack-api']}))
            ranges = root / 'ranges.json'
            ranges.write_text('{"registry":{"min":1,"max":2}}')
            args = ['portable-native-release.py', '--catalog', str(source), '--release-id', 'v0.1.13', '--generation', '1', '--system-version', '0.1.13', '--artifact-overrides', str(overrides), '--schema-ranges', str(ranges), '--asset-release', 'v0.1.11', '--output', str(root / 'release')]
            output = io.StringIO()
            with patch('sys.argv', args), redirect_stdout(output):
                producer.main()
            result = json.loads(output.getvalue())
            self.assertFalse(result['signed'])
            self.assertFalse(result['runtime_qualified'])
            self.assertFalse(result['published'])
            self.assertEqual(len(result['files']), 2)
            payload = json.loads((root / 'release/system-update-local-darwin-arm64.payload.json').read_text())
            self.assertEqual(payload['artifacts']['studio']['source_commit'], 'a' * 40)
            self.assertIn('/v0.1.11/', payload['artifacts']['studio']['uri'])

    def test_cli_rejects_bad_input_without_partial_output(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / 'catalog.json'
            source.write_text('{}')
            args = ['portable-native-release.py', '--catalog', str(source), '--release-id', 'v1', '--generation', '1', '--system-version', '1', '--output', str(root / 'release')]
            with patch('sys.argv', args), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as raised:
                producer.main()
            self.assertEqual(raised.exception.code, 1)
            self.assertFalse((root / 'release').exists())

    def test_rejects_symlinked_output_and_signature_without_key(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            real = root / 'actual'
            real.mkdir()
            linked = root / 'link'
            linked.symlink_to(real)
            for output, kw in [(linked, {}), (real, {'signature': root / 'signature'})]:
                with self.assertRaises(ValueError):
                    producer.write_release(output, catalog(), build(), scope='local', **kw)
            self.assertEqual(list(real.iterdir()), [])

    def test_invalid_file_and_initializer_paths_fail(self):
        for field, value in [('files', [{'path': '../credentials', 'content': 'secret'}]), ('initialise', [{'service': 'studio', 'unlessExists': '/private/db'}]), ('readiness', {'foreign': {'tcpPort': 'http'}})]:
            c = catalog()
            c[field] = value
            with self.assertRaises(ValueError):
                build(c)


if __name__ == '__main__':
    unittest.main()
