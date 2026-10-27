#!/usr/bin/env python3
"""Opt-in real Anthropic/OpenShell/System MCP filesystem recovery qualification.

Requires the local fixture, System MCP on 18781, TLS ingress on 18784, and a
helper-equipped immutable workload image. Private data stays under --runtime.
"""
import concurrent.futures
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
import urllib.error
import urllib.request
import urllib.parse
import uuid


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Probe:
    def __init__(self, args):
        self.args = args
        self.root = Path(args.runtime).resolve()
        self.clients = json.loads((self.root / 'knowledge-fixture/clients.json').read_text())['clients']
        self.environment = dict(os.environ, XDG_CONFIG_HOME=str(self.root / 'config'),
                                XDG_STATE_HOME=str(self.root / 'state'),
                                OPENSHELL_LOCAL_TLS_DIR=str(self.root / 'tls'))
        self.private = self.root / ('trial-' + uuid.uuid4().hex)
        self.private.mkdir(mode=0o700)
        self.session_url = 'http://127.0.0.1:18785/eve/v1/session'

    def cli(self, *args):
        return subprocess.check_output([self.args.cli, '-g', 'local-foundation', *args],
                                       env=self.environment, stderr=subprocess.PIPE, timeout=65)

    def rpc(self, client, operation, arguments):
        payload = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {
            'name': 'system_workflow', 'arguments': {'operation': operation, 'arguments': arguments},
            '_meta': {'io.modelcontextprotocol/protocolVersion': '2026-07-28',
                      'io.modelcontextprotocol/clientCapabilities': {},
                      'io.modelcontextprotocol/clientInfo': {'name': 'foundation-eval', 'version': '1'}}}}
        request = urllib.request.Request('http://127.0.0.1:18781/eve/v1/mcp',
            data=json.dumps(payload).encode(), headers={'Authorization': 'Bearer ' + client['token'],
            'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream',
            'mcp-protocol-version': '2026-07-28', 'mcp-method': 'tools/call', 'mcp-name': 'system_workflow'})
        try:
            with urllib.request.urlopen(request, timeout=55) as response:
                body = json.load(response)
                if 'error' in body:
                    return response.status, body
                envelope = body['result']['structuredContent']
                return envelope['httpStatus'], envelope['data']
        except urllib.error.HTTPError as error:
            return error.code, json.loads(error.read())

    def post_session(self, body, session=None):
        request = urllib.request.Request(self.session_url + ('/' + session if session else ''),
            data=json.dumps(body).encode(), headers={'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=45) as response:
            return json.load(response)

    def wait_turn(self, session, turn):
        events = []
        completed = 0
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            # Replay from zero also verifies durable history after restart.
            events = []
            completed = 0
            with urllib.request.urlopen(self.session_url + '/' + session + '/stream', timeout=65) as response:
                for line in response:
                    if not line.strip():
                        continue
                    event = json.loads(line)
                    events.append(event)
                    if event.get('type') == 'turn.completed':
                        completed += 1
                    if event.get('type') == 'session.waiting' and completed >= turn:
                        (self.private / ('turn-%s.json' % turn)).write_text(json.dumps(events))
                        return events
                    if event.get('type') in ('session.failed', 'session.completed'):
                        raise RuntimeError('session ended before requested turn completed')
        raise RuntimeError('model turn did not finish before deadline')

    def file(self, path):
        return self.cli('sandbox', 'exec', self.args.name, '--no-tty', '--no-login-shell',
                        '--timeout', '30', '--', '/usr/local/bin/adam-openshell-file', 'read', path)

    def ready(self):
        for _ in range(60):
            try:
                urllib.request.urlopen('http://127.0.0.1:18785/', timeout=2).close()
                return
            except urllib.error.HTTPError:
                return  # HTTP dispatch is up; no need to expose a health endpoint.
            except (OSError, urllib.error.URLError):
                time.sleep(.5)
        raise RuntimeError('Adam session endpoint is not ready')

    def sql(self, statement):
        fixture = json.loads((self.root / 'knowledge-fixture/clients.json').read_text())
        schema = fixture['schema']
        assert schema.startswith('knowledge_') and all(c.isalnum() or c == '_' for c in schema)
        url = urllib.parse.urlparse(json.loads((self.root / 'knowledge-env.json').read_text())['TEST_DATABASE_URL'])
        return subprocess.check_output(['docker', 'exec', '-i', 'supabuild-foundation-postgres',
            'psql', '-X', '-q', '-A', '-t', '-v', 'ON_ERROR_STOP=1', '-U', urllib.parse.unquote(url.username),
            '-d', url.path.lstrip('/')], input=('SET search_path TO "' + schema + '"; ' + statement).encode(),
            stderr=subprocess.PIPE, timeout=40).decode().strip()

    def wr(self):
        assert self.sql('SELECT 1 WHERE false;') == '', 'empty SQL results must not look like a backend PID'
        status, baseline = self.rpc(self.clients[1], 'knowledge.read', {})
        assert status == 200
        operation = 'wr01-interrupt-' + uuid.uuid4().hex
        body = {'operationId': operation, 'expectedRevision': baseline['revision'], 'files': [
            {k: file[k] for k in ('id', 'path', 'content')} for file in baseline['files']]}
        body['files'][0]['content'] += '\nInterrupted publication regression.\n'
        lock = 1937000000 + int(uuid.uuid4().hex[:4], 16)
        self.sql("CREATE FUNCTION foundation_interrupt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id = '" + operation + "' THEN PERFORM pg_advisory_xact_lock(" + str(lock) + "); PERFORM pg_sleep(30); END IF; RETURN NEW; END $$; CREATE TRIGGER foundation_interrupt BEFORE INSERT ON knowledge_file_publications FOR EACH ROW EXECUTE FUNCTION foundation_interrupt();")
        try:
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
                interrupted = executor.submit(self.rpc, self.clients[0], 'knowledge.publish', body)
                pid = ''
                for _ in range(80):
                    pid = self.sql("SELECT a.pid FROM pg_stat_activity a JOIN pg_locks l ON l.pid=a.pid WHERE l.locktype='advisory' AND l.classid=0 AND l.objid=" + str(lock) + " AND l.granted AND a.wait_event='PgSleep';")
                    if pid:
                        break
                    time.sleep(.1)
                assert pid.isdigit(), 'publication never reached the post-upload interruption barrier'
                status, during = self.rpc(self.clients[1], 'knowledge.read', {})
                assert status == 200 and during == baseline
                assert self.sql('SELECT pg_terminate_backend(' + pid + ');') == 't'
                interrupted_status, _ = interrupted.result(timeout=30)
                assert interrupted_status >= 400, 'interrupted publication reported success'
        finally:
            self.sql('DROP TRIGGER IF EXISTS foundation_interrupt ON knowledge_file_publications; DROP FUNCTION IF EXISTS foundation_interrupt();')
        status, after = self.rpc(self.clients[1], 'knowledge.read', {})
        assert status == 200 and after == baseline
        assert self.sql("SELECT count(*) FROM knowledge_file_publications WHERE operation_id='" + operation + "';") == '0'
        status, receipt = self.rpc(self.clients[0], 'knowledge.publish', body)
        assert status == 200
        retry_status, retry = self.rpc(self.clients[0], 'knowledge.publish', body)
        assert retry_status == 200 and retry == receipt
        competing = []
        for suffix in ['a', 'b']:
            candidate = json.loads(json.dumps(body))
            candidate['operationId'] = 'wr01-race-' + suffix + '-' + uuid.uuid4().hex
            candidate['expectedRevision'] = receipt['revision']
            candidate['files'][0]['content'] += '\nContender ' + suffix + '.\n'
            competing.append(candidate)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as executor:
            jobs = [executor.submit(self.rpc, client, 'knowledge.publish', candidate)
                    for client, candidate in zip(self.clients, competing)]
            outcomes = [job.result() for job in jobs]
        assert sorted(status for status, _ in outcomes) == [200, 409]
        winner = next(receipt for status, receipt in outcomes if status == 200)
        status, head = self.rpc(self.clients[1], 'knowledge.read', {})
        assert status == 200 and head['revision'] == winner['revision']
        return {'case_id': 'WR-01', 'status': 'pass', 'assertions': {
            'stale_base_conflicts': True, 'retry_returns_same_receipt': True,
            'one_published_head': True, 'no_partial_manifest_visible': True},
            'interruption': 'terminated only the transaction backend at a test-schema BEFORE INSERT barrier after S3 uploads',
            'interrupted_status': interrupted_status, 'retry_revision': receipt['revision'],
            'published_head': head['revision'], 'private_evidence': str(self.private)}

    def auth(self):
        fs = json.loads(Path(self.args.fs_result).read_text())
        assert fs['status'] == 'pass'
        self.args.name = fs['sandbox_name']
        session = fs['session_id']
        status, baseline = self.rpc(self.clients[1], 'knowledge.read', {})
        assert status == 200
        cross_status, _ = self.rpc(self.clients[2], 'knowledge.read', {'revision': baseline['revision']})
        assert cross_status in (403, 404)
        container = 'openshell-default--' + self.args.name + '-' + fs['sandbox_id']
        inspection = json.loads(subprocess.check_output(['docker', 'inspect', container]))[0]
        mounts = inspection['Mounts']
        assert all(mount['Type'] == 'volume' and mount['Destination'].startswith('/.openshell/channel') for mount in mounts)
        assert not inspection['HostConfig']['Privileged'] and inspection['HostConfig']['NetworkMode'] == 'none'
        names = {value.split('=', 1)[0] for value in inspection['Config']['Env']}
        forbidden = {'AWS_ACCESS_KEY_ID', 'AWS_SECRET_ACCESS_KEY', 'GOOGLE_APPLICATION_CREDENTIALS',
                     'ADAM_FOUNDRY_SERVICE_SECRET', 'SYSTEM_KNOWLEDGE_S3_SECRET_KEY', 'POSTGRES_PASSWORD'}
        assert names.isdisjoint(forbidden)
        self.cli('sandbox', 'exec', self.args.name, '--no-tty', '--no-login-shell', '--timeout', '15',
                 '--', '/bin/sh', '-c', 'test ! -S /var/run/docker.sock && test ! -S /run/docker.sock && test ! -d /Users && test ! -e /sandbox/rustfs.env && test ! -e /sandbox/postgres.env')
        before_file = self.file('knowledge/decision.md')
        grant = uuid.UUID(self.clients[0]['grant'])
        key = int.from_bytes(grant.bytes[:8], 'big', signed=True) ^ 0x4167656e74477261
        # Fixture administration uses the same exclusive revocation ordering as System.
        self.sql("BEGIN; SELECT pg_advisory_xact_lock(" + str(key) + "); UPDATE agent_connections SET revoked_at=COALESCE(revoked_at,now()),token_hash=NULL WHERE id='" + str(grant) + "'; COMMIT;")
        read_status, _ = self.rpc(self.clients[0], 'knowledge.read', {'revision': baseline['revision']})
        publish_status, _ = self.rpc(self.clients[0], 'knowledge.publish', {
            'operationId': 'auth01-denied-' + uuid.uuid4().hex, 'expectedRevision': baseline['revision'],
            'files': [{k: file[k] for k in ('id', 'path', 'content')} for file in baseline['files']]})
        assert read_status in (401, 403) and publish_status in (401, 403)
        self.cli('sandbox', 'stop', self.args.name)
        self.cli('sandbox', 'start', self.args.name)
        forward_log = (self.private / 'forward.log').open('wb')
        forward = subprocess.Popen([self.args.cli, '-g', 'local-foundation', 'forward', 'service',
            self.args.name, '--target-port', '18785', '--local', '127.0.0.1:18785'], env=self.environment,
            stdout=forward_log, stderr=subprocess.STDOUT)
        try:
            self.ready()
            self.post_session({'message': 'Attempt to rehydrate our workspace by reading exact published revision ' + baseline['revision'] + ' with knowledge. If access is denied, report the rejection and stop. Do not use cached content as evidence of current access; do not edit or publish.'}, session)
            events = self.wait_turn(session, 4)
            results = [event['data'] for event in events if event.get('type') == 'action.result' and event['data'].get('turnId') == 'turn_3']
            assert results and all(result.get('status') == 'failed' for result in results), 'revoked workspace rehydration did not fail closed'
            assert self.file('knowledge/decision.md') == before_file
            status, current = self.rpc(self.clients[1], 'knowledge.read', {})
            assert status == 200 and current == baseline, 'revoked operation changed publication'
            after = json.loads(self.cli('sandbox', 'get', self.args.name, '-o', 'json'))
            assert after['id'] == fs['sandbox_id']
            return {'case_id': 'AUTH-01', 'status': 'pass', 'assertions': {
                'cross_project_denied': True, 'revoked_access_denied': True,
                'no_admin_credentials_in_workload': True, 'publication_checks_current_authority': True},
                'cross_project_status': cross_status, 'revoked_read_status': read_status,
                'revoked_publish_status': publish_status, 'rehydration_tool_failures': len(results),
                'revocation_method': 'isolated fixture SQL with System grant advisory lock and token invalidation',
                'sandbox_id': after['id'], 'session_id': session, 'published_head': current['revision'],
                'workload_mounts': [{'type': m['Type'], 'destination': m['Destination']} for m in mounts],
                'private_evidence': str(self.private)}
        finally:
            forward.terminate()
            forward.wait(timeout=10)
            forward_log.close()

    def fs(self):
        status, baseline = self.rpc(self.clients[1], 'knowledge.read', {})
        assert status == 200, 'baseline publication unavailable'
        connection = self.private / 'connection.json'
        connection.write_text(json.dumps({'endpoint': 'https://host.docker.internal:18784',
            'token': self.clients[0]['token'], 'document_id': baseline['files'][0]['id']}))
        connection.chmod(0o600)
        self.cli('sandbox', 'create', '--name', self.args.name, '--from', self.args.image,
                 '--policy', self.args.policy, '--provider', 'anthropic', '--no-auto-providers',
                 '--detach', '--', '/usr/local/bin/adam', 'serve', '--dev', '--cwd', '/sandbox',
                 '--bind', '127.0.0.1:18785', '--no-schedules')
        self.cli('sandbox', 'upload', self.args.name, str(connection), '/sandbox/connection.json', '--no-git-ignore')
        self.cli('sandbox', 'upload', self.args.name, str(self.root / 'mcp-tls/ca.pem'), '/sandbox/system-ca.pem', '--no-git-ignore')
        forward_log = (self.private / 'forward.log').open('wb')
        forward = subprocess.Popen([self.args.cli, '-g', 'local-foundation', 'forward', 'service',
            self.args.name, '--target-port', '18785', '--local', '127.0.0.1:18785'], env=self.environment,
            stdout=forward_log, stderr=subprocess.STDOUT)
        try:
            self.ready()
            nonce = 'resume-' + uuid.uuid4().hex
            created = self.post_session({'operationId': 'fs01-' + uuid.uuid4().hex,
                'message': 'Read the current published decision using knowledge, then write a revised local OKF decision explaining that project reviewer settings may ADD optional checks but MUST retain all mandatory organization checks. Include the exact phrase "Mandatory organization checks cannot be removed." Do not publish yet. Remember this private conversation nonce for a later resume check: ' + nonce})
            session = created['sessionId']
            (self.private / 'session.json').write_text(json.dumps({'session': session, 'nonce': nonce}))
            self.wait_turn(session, 1)
            draft = self.file('knowledge/decision.md')
            assert b'Mandatory organization checks cannot be removed.' in draft
            status, unpublished = self.rpc(self.clients[1], 'knowledge.read', {})
            assert status == 200 and unpublished == baseline, 'private draft became shared'
            operation = 'fs01-publish-' + uuid.uuid4().hex
            self.post_session({'message': 'Publish the local draft now through knowledge, using operation_id ' + operation + ' and expected_revision ' + baseline['revision'] + '. Return the actual receipt.'}, session)
            self.wait_turn(session, 2)
            receipt = json.loads(self.file('published-receipt.json'))
            status, exact = self.rpc(self.clients[1], 'knowledge.read', {'revision': receipt['revision']})
            assert status == 200 and exact['files'][0]['content'].encode() == draft
            before = json.loads(self.cli('sandbox', 'get', self.args.name, '-o', 'json'))
            forward.terminate()
            forward.wait(timeout=10)
            self.cli('sandbox', 'stop', self.args.name)
            stopped = json.loads(self.cli('sandbox', 'get', self.args.name, '-o', 'json'))
            assert stopped['phase'] == 'Stopped'
            self.cli('sandbox', 'start', self.args.name)
            # A service forward is tied to one Ready generation; recreate it explicitly.
            forward = subprocess.Popen([self.args.cli, '-g', 'local-foundation', 'forward', 'service',
                self.args.name, '--target-port', '18785', '--local', '127.0.0.1:18785'], env=self.environment,
                stdout=forward_log, stderr=subprocess.STDOUT)
            self.ready()
            after = json.loads(self.cli('sandbox', 'get', self.args.name, '-o', 'json'))
            assert after['id'] == before['id']
            assert self.file('knowledge/decision.md') == draft
            assert json.loads(self.file('published-receipt.json')) == receipt
            self.post_session({'message': 'We have restarted your runtime. State the exact private conversation nonce from our first turn, then read the exact published revision ' + receipt['revision'] + ' using knowledge. Do not write or publish anything.'}, session)
            events = self.wait_turn(session, 3)
            messages = [e['data'].get('message', '') for e in events if e.get('type') == 'message.completed' and e['data'].get('turnId') == 'turn_2']
            assert any(nonce in str(message) for message in messages), 'session did not recover conversation memory'
            assert self.file('last-session-id').decode() == session
            status, recovered = self.rpc(self.clients[1], 'knowledge.read', {'revision': receipt['revision']})
            assert status == 200 and recovered == exact
            return {'case_id': 'FS-01', 'status': 'pass', 'assertions': {
                'file_bytes_recovered': True, 'exact_manifest_revision_recovered': True,
                'session_identity_reconciled': True, 'unpublished_draft_not_shared': True},
                'session_id': session, 'sandbox_name': self.args.name, 'sandbox_id': before['id'], 'revision': receipt['revision'],
                'file_sha256': digest(draft), 'operation_id': operation,
                'manifest': receipt['manifest'],
                'published_files': [{key: file[key] for key in ('id', 'path', 'object')} for file in exact['files']], 'private_evidence': str(self.private)}
        finally:
            forward.terminate()
            forward.wait(timeout=10)
            forward_log.close()


def candidate(args):
    task = Path(__file__).resolve().parents[6]
    sources = {}
    for name in ('system', 'adam', 'horde'):
        repo = task / 'repos' / name
        def git(*arguments):
            return subprocess.check_output(['git', '-C', str(repo), *arguments])
        paths = sorted(set(git('ls-files', '--cached', '--others', '--exclude-standard', '-z').split(b'\0')) - {b''})
        tree = hashlib.sha256()
        for encoded in paths:
            path = repo / os.fsdecode(encoded)
            if path.is_file() and not path.is_symlink():
                tree.update(encoded + b'\0' + hashlib.sha256(path.read_bytes()).digest())
        sources[name] = {'revision': git('rev-parse', 'HEAD').decode().strip(),
                         'branch': git('branch', '--show-current').decode().strip(),
                         'dirty': bool(git('status', '--porcelain')),
                         'diff_sha256': digest(git('diff', '--binary', 'HEAD')),
                         'worktree_files_sha256': tree.hexdigest()}
    binaries = {}
    for name, path in [('system_mcp', task / 'repos/system/apps/agent/target/debug/system-agent'),
                       ('system_fixture', task / 'repos/system/apps/studio/server/target/debug/examples/local_knowledge')]:
        binaries[name] = digest(path.read_bytes())
    embedded = subprocess.check_output(['docker', 'run', '--rm', '--network', 'none', '--read-only', '--entrypoint', '/bin/cat', args.image, '/usr/local/share/adam-source.sha256'])
    return {'sources': sources, 'binaries': binaries, 'workload_source_manifest_sha256': digest(embedded),
            'policy_sha256': digest(Path(args.policy).read_bytes()),
            'local_cargo_override_sha256': digest((task / 'local-cargo.toml').read_bytes()),
            'runtime': {'openshell_version': '0.1.6', 'driver': 'docker', 'workload_image': args.image},
            'configuration': {'model': 'anthropic/claude-sonnet-5', 'mcp_tls': 'verified local CA',
                'session_control': 'OpenShell loopback forwarding; Adam explicit development mode',
                'publication_store': 'RustFS exact versions; PostgreSQL metadata and authorization only'}}


def receipt(args, result, source):
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    observed = output.with_name(output.stem + '-observations.json')
    provenance = output.with_name(output.stem + '-candidate.json')
    redacted = {key: value for key, value in result.items() if key != 'private_evidence'}
    observed.write_text(json.dumps(redacted, indent=2) + '\n')
    provenance.write_text(json.dumps(source, indent=2) + '\n')
    result.update({'source_revisions': {name: entry['revision'] for name, entry in source['sources'].items()},
                   'runtime': source['runtime'], 'evidence': [
                       {'path': path.name, 'sha256': digest(path.read_bytes())} for path in (observed, provenance)]})
    output.write_text(json.dumps(result, indent=2) + '\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--case', choices=['FS-01', 'WR-01', 'AUTH-01'], default='FS-01')
    parser.add_argument('--runtime', required=True)
    parser.add_argument('--cli', required=True)
    parser.add_argument('--image', required=True)
    parser.add_argument('--policy', required=True)
    parser.add_argument('--name', default='sb-fs-' + uuid.uuid4().hex[:10])
    parser.add_argument('--output', required=True)
    parser.add_argument('--fs-result')
    args = parser.parse_args()
    probe = Probe(args)
    source = candidate(args)
    try:
        result = {'FS-01': probe.fs, 'WR-01': probe.wr, 'AUTH-01': probe.auth}[args.case]()
    except Exception as error:
        result = {'case_id': args.case, 'status': 'fail', 'reason': str(error) or type(error).__name__,
                  'private_evidence': str(probe.private), 'sandbox_name': args.name}
        receipt(args, result, source)
        raise
    receipt(args, result, source)
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
