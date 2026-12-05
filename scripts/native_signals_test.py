#!/usr/bin/env python3
"""Native Signals receives telemetry: collector service, Signals settings, ClickStack operator."""
import copy
import http.server
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import native_signals
from native_catalog import validate_port_references

SCRIPT = Path(__file__).resolve().parent / 'native-clickstack-operator.cjs'


def catalog():
    def service(artifact, executable, ports, environment=None):
        return {'artifact': artifact, 'role': 'service', 'executable': executable, 'arguments': [],
                'environment': environment or {}, 'inheritEnvironment': [], 'ports': ports, 'stateDirectories': []}
    return {
        'profile': {'artifacts': {}, 'services': {
            'clickhouse': service('clickhouse', 'bin/clickhouse', {'http': 17406, 'tcp': 17417}),
            'clickstack-api': service('node', 'bin/node', {'http': 17418, 'opamp': 17419},
                                      {'LD_LIBRARY_PATH': '{artifact}/lib:{artifact:clickstack}/lib'}),
            'signals': service('signals', 'bin/signals', {'http': 17404},
                               {'LD_LIBRARY_PATH': '{artifact}/lib', 'LISTEN_ADDR': '127.0.0.1:{port:http}'}),
            'clickstack': service('node', 'bin/node', {'http': 17408}),
            'dependency-preparation': service('studio', 'launch.py', {'http': 17426}),
            'studio': service('studio', 'studio/bin/studio', {'http': 17410}),
        }},
        'order': ['clickhouse', 'clickstack-api', 'clickstack', 'signals', 'dependency-preparation', 'studio'],
        'readiness': {}, 'initialise': [], 'files': [{'path': 'config/clickhouse.xml', 'content': '<clickhouse><path>{state}/data/clickhouse/data/</path></clickhouse>', 'overwrite': False}],
    }


class CatalogTest(unittest.TestCase):
    def test_adds_the_collector_and_signals_ingestion_settings(self):
        result = native_signals.configure_catalog(catalog(), True)
        services = result['profile']['services']
        collector = services['signals-collector']
        self.assertEqual((collector['artifact'], collector['executable']), ('signals', 'bin/signals-collector'))
        self.assertEqual(collector['arguments'], ['--config', '{artifact}/share/signals-collector.yaml'])
        # 17426 is taken by another service, so the collector takes the next free port.
        self.assertEqual(collector['ports'], {'http': 17427})
        self.assertEqual(collector['environment']['CLICKHOUSE_ENDPOINT'], 'tcp://127.0.0.1:{port:clickhouse/tcp}')
        self.assertEqual(collector['environment']['SIGNALS_COLLECTOR_ENDPOINT'], '127.0.0.1:{port:http}')
        self.assertEqual(collector['environment']['LD_LIBRARY_PATH'], '{artifact}/lib')
        self.assertEqual(result['order'], ['clickhouse', 'clickstack-api', 'clickstack', 'signals-collector', 'signals',
                                           'dependency-preparation', 'studio'])
        self.assertEqual(result['readiness']['signals-collector'], {'tcpPort': 'http'})
        environment = services['signals']['environment']
        self.assertEqual(environment['OTLP_COLLECTOR_URL'], 'http://127.0.0.1:{port:signals-collector/http}')
        provisioning = json.loads(environment['CLICKSTACK_PROVISIONING_JSON'])
        self.assertEqual(provisioning, {
            'origin': 'http://127.0.0.1:{port:clickstack-api/http}', 'email': native_signals.OPERATOR_EMAIL,
            'password': 'Signals1.{uuid:clickstack-operator}', 'clickhouse_host': 'http://127.0.0.1:{port:clickhouse/http}'})
        validate_port_references(result)

    def test_clickhouse_keeps_the_readers_signals_creates(self):
        result = native_signals.configure_catalog(catalog(), True)
        (config,) = [item for item in result['files'] if item['path'] == 'config/clickhouse.xml']
        self.assertEqual(config['content'], '<clickhouse><path>{state}/data/clickhouse/data/</path>'
                         '<access_control_path>{state}/data/clickhouse/access/</access_control_path></clickhouse>')
        self.assertTrue(config['overwrite'])

    def test_the_operator_password_is_generated_by_the_installation(self):
        text = json.dumps(native_signals.configure_catalog(catalog(), True))
        self.assertIn('{uuid:clickstack-operator}', text)
        provisioning = json.loads(native_signals.configure_catalog(catalog(), True)['profile']['services']['signals']
                                  ['environment']['CLICKSTACK_PROVISIONING_JSON'])
        self.assertNotRegex(provisioning['password'].replace('{uuid:clickstack-operator}', ''), r'[0-9a-f]{8}-')

    def test_registers_the_operator_once_clickstack_runs(self):
        result = native_signals.configure_catalog(catalog(), True)
        (step,) = result['initialise']
        self.assertEqual((step['service'], step['artifact'], step['executable']), ('clickstack', 'node', 'bin/node'))
        self.assertEqual(step['arguments'], ['{state}/config/clickstack-operator.cjs'])
        self.assertEqual(step['environment']['LD_LIBRARY_PATH'], '{artifact}/lib:{artifact:clickstack}/lib')
        self.assertEqual(step['environment']['CLICKSTACK_OPERATOR_PASSWORD'],
                         json.loads(result['profile']['services']['signals']['environment']
                                    ['CLICKSTACK_PROVISIONING_JSON'])['password'])
        (script,) = [item for item in result['files'] if item['path'] == 'config/clickstack-operator.cjs']
        self.assertEqual(script['content'], SCRIPT.read_text())

    def test_running_it_again_changes_nothing(self):
        once = native_signals.configure_catalog(catalog(), True)
        self.assertEqual(native_signals.configure_catalog(copy.deepcopy(once), True), once)

    def test_an_older_signals_archive_leaves_the_catalog_as_it_is(self):
        self.assertEqual(native_signals.configure_catalog(catalog(), False), catalog())
        without_clickstack = catalog()
        del without_clickstack['profile']['services']['clickstack-api']
        self.assertEqual(native_signals.configure_catalog(copy.deepcopy(without_clickstack), True), without_clickstack)

    def test_reads_a_component_file_from_a_payload_or_an_archive(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            write(root / 'payload', {'bin/signals-collector': b'collector'})
            self.assertEqual(native_signals.member(root / 'payload', 'bin/signals-collector'), b'collector')
            self.assertIsNone(native_signals.member(root / 'payload', 'share/signals-collector.yaml'))
            with tarfile.open(root / 'signals.tar.gz', 'w:gz') as bundle:
                bundle.add(root / 'payload/bin/signals-collector', './bin/signals-collector')
            self.assertEqual(native_signals.member(root / 'signals.tar.gz', 'bin/signals-collector'), b'collector')
            self.assertIsNone(native_signals.member(root / 'signals.tar.gz', 'bin/signals'))


def write(root, files):
    for name, content in files.items():
        (Path(root) / name).parent.mkdir(parents=True, exist_ok=True)
        (Path(root) / name).write_bytes(content)


COLLECTOR_FILES = {'bin/signals-collector': b'collector', 'share/signals-collector.yaml': b'config'}
NEW_HELPER = {'bin/system': b'\x7fELF ... signals-collector ...'}
OLD_HELPER = {'bin/system': b'\x7fELF ... clickstack-api ...'}


class ReadinessTest(unittest.TestCase):
    """The collector is added only with a Signals that carries it and a CLI that stops it."""

    def test_payload_producer(self):
        for signals, helper, expected in ((COLLECTOR_FILES, NEW_HELPER, True), (COLLECTOR_FILES, OLD_HELPER, False),
                                          ({'bin/signals': b'x'}, NEW_HELPER, False)):
            with tempfile.TemporaryDirectory() as root:
                write(Path(root) / 'signals', signals)
                write(Path(root) / 'system-helper', helper)
                self.assertEqual(native_signals.components_ready(root), expected)

    def test_mac_producer_reads_retained_payloads_and_reused_archives(self):
        spec = importlib.util.spec_from_file_location('managed_native_catalog', Path(__file__).with_name('managed-native-catalog.py'))
        managed = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(managed)
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            write(root / 'payloads/signals', COLLECTOR_FILES)
            for name, helper in (('new', NEW_HELPER), ('old', OLD_HELPER)):
                write(root / name, helper)
                with tarfile.open(root / (name + '.tar.gz'), 'w:gz') as bundle:
                    bundle.add(root / name / 'bin/system', './bin/system')
            plan = {'components': {'signals': {}}}
            ready = lambda name: managed.collector_ready(native_signals, plan, root / 'payloads',
                                                         {'system-helper': {'archive': str(root / (name + '.tar.gz'))}})
            self.assertTrue(ready('new'))
            self.assertFalse(ready('old'))


class PointTest(unittest.TestCase):
    """A Linux point replaces one component; the other comes from the signed baseline."""

    def setUp(self):
        spec = importlib.util.spec_from_file_location('linux_producer', Path(__file__).with_name('native-host-amd64.py'))
        self.producer = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.producer)

    def splice(self, helper, manifest='manifest.json'):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            write(root / 'signals', COLLECTOR_FILES)
            write(root / 'helper', helper)
            with tarfile.open(root / 'helper.tar.gz', 'w:gz') as bundle:
                bundle.add(root / 'helper/bin/system', 'bin/system')
            fetched = []
            def baseline_component(native_baseline, name, directory):
                fetched.append(name)
                return root / 'helper.tar.gz'
            self.producer.baseline_component = baseline_component
            result = catalog()
            self.producer.signals_collector_catalog(result, 'signals', root / 'signals', manifest)
            return result, fetched

    def test_a_signals_point_adds_the_collector_when_the_baseline_cli_stops_it(self):
        result, fetched = self.splice(NEW_HELPER)
        self.assertEqual(fetched, ['system-helper'])
        self.assertIn('signals-collector', result['profile']['services'])
        self.assertEqual(self.splice(OLD_HELPER)[0], catalog())
        self.assertEqual(self.splice(NEW_HELPER, manifest=None), (catalog(), []))

    def test_a_catalog_that_has_the_collector_fetches_nothing(self):
        once = native_signals.configure_catalog(catalog(), True)
        again = copy.deepcopy(once)
        self.producer.signals_collector_catalog(again, 'studio', Path('/nonexistent'), 'manifest.json')
        self.assertEqual(again, once)


class ClickStack(http.server.BaseHTTPRequestHandler):
    team = False
    password = None
    calls = []

    def log_message(self, *args):
        pass

    def reply(self, status, body=b'{}'):
        self.send_response(status)
        self.send_header('content-type', 'application/json')
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.calls.append(('GET', self.path, None))
        self.reply(200, json.dumps({'isTeamExisting': ClickStack.team}).encode())

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['content-length'])))
        self.calls.append(('POST', self.path, body))
        if self.path == '/register/password' and not ClickStack.team:
            ClickStack.team, ClickStack.password = True, body['password']
            self.reply(200)
        elif self.path == '/login/password':
            self.reply(303 if body['password'] == ClickStack.password else 401)
        else:
            self.reply(400)


@unittest.skipUnless(shutil.which('node'), 'Node is required to run the ClickStack operator step')
class OperatorTest(unittest.TestCase):
    def setUp(self):
        ClickStack.team, ClickStack.password, ClickStack.calls = False, None, []
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), ClickStack)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.shutdown)

    def run_step(self, password='Signals-' + '1-generated', origin=None, patience='90000'):
        environment = {'CLICKSTACK_ORIGIN': origin or 'http://127.0.0.1:%d' % self.server.server_port,
                       'CLICKSTACK_OPERATOR_EMAIL': native_signals.OPERATOR_EMAIL,
                       'CLICKSTACK_OPERATOR_PASSWORD': password, 'CLICKSTACK_OPERATOR_PATIENCE_MS': patience}
        return subprocess.run([shutil.which('node'), str(SCRIPT)], env=environment, capture_output=True, text=True, timeout=60)

    def test_creates_the_operator_once_and_keeps_it(self):
        first = self.run_step()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn(('POST', '/register/password', {'email': native_signals.OPERATOR_EMAIL,
                       'password': 'Signals-' + '1-generated', 'confirmPassword': 'Signals-' + '1-generated'}), ClickStack.calls)
        second = self.run_step()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn('already present', second.stdout)
        self.assertEqual(len([call for call in ClickStack.calls if call[1] == '/register/password']), 1)

    def test_another_first_account_does_not_stop_signals(self):
        ClickStack.team, ClickStack.password = True, 'someone-else'
        result = self.run_step()
        self.assertEqual(result.returncode, 0)
        self.assertIn('different first account', result.stderr)

    def test_an_unreachable_clickstack_fails_the_step(self):
        result = self.run_step(origin='http://127.0.0.1:9', patience='100')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('did not answer', result.stderr)
        self.assertNotIn('Signals-' + '1-generated', result.stderr + result.stdout)


if __name__ == '__main__':
    unittest.main()
