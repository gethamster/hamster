#!/usr/bin/env python3
"""Exercise real standalone Studio auth/work with an isolated temporary database.

The PostgreSQL control connection creates and drops only a random test database.
No existing application tables, accounts, sessions, or model credentials are used.
"""
import argparse
import http.cookiejar
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--postgres-container', required=True)
    parser.add_argument('--runtime-env', type=Path)
    parser.add_argument('--web-dir', type=Path, required=True)
    parser.add_argument('--browser-fixture', type=Path)
    parser.add_argument('--run-rust-regression', action='store_true')
    args = parser.parse_args()
    private = json.loads(args.runtime_env.read_text()) if args.runtime_env else os.environ
    original = urllib.parse.urlsplit(private.get('TEST_DATABASE_URL') or private['DATABASE_URL'])
    database = 'studio_standalone_' + uuid.uuid4().hex
    database_url = urllib.parse.urlunsplit(original._replace(path='/' + database))
    role = urllib.parse.unquote(original.username)

    def sql(statement, db=database):
        result = subprocess.run(['docker', 'exec', '-i', args.postgres_container,
            'psql', '-X', '-A', '-t', '-w', '-v', 'ON_ERROR_STOP=1', '-U', role,
            '-d', db], input=statement, text=True, capture_output=True, check=True)
        return result.stdout.strip()

    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    port = sock.getsockname()[1]
    sock.close()
    origin = f'http://localhost:{port}'
    password = secrets.token_urlsafe(24)
    setup_token = secrets.token_urlsafe(32)
    process = None
    checks = []
    sql(f'CREATE DATABASE {database}', original.path.lstrip('/'))
    try:
        with tempfile.TemporaryDirectory(prefix='studio-standalone-') as directory:
            root = Path(directory)
            token_file = root / 'setup-token'
            token_file.write_text(setup_token)
            token_file.chmod(0o600)
            log = (root / 'server.log').open('w')
            # Invalid outbound proxies make accidental external auth fail. The
            # test client bypasses them and contacts only this loopback origin.
            environment = {k: v for k, v in os.environ.items()
                if not k.startswith(('FOUNDRY_', 'STUDIO_', 'SYSTEM_SETUP_'))}
            environment.update(DATABASE_URL=database_url, FOUNDRY_BIND=f'127.0.0.1:{port}',
                FOUNDRY_PUBLIC_ORIGIN=origin, FOUNDRY_WEB_DIR=str(args.web_dir.resolve()),
                FOUNDRY_LOCAL_AUTH='true', FOUNDRY_LOCAL_SETUP_TOKEN_FILE=str(token_file),
                HTTP_PROXY='http://127.0.0.1:1', HTTPS_PROXY='http://127.0.0.1:1',
                ALL_PROXY='http://127.0.0.1:1', NO_PROXY='')

            def start():
                child = subprocess.Popen([str(args.binary.resolve())], env=environment,
                    stdout=log, stderr=log)
                for _ in range(200):
                    if child.poll() is not None:
                        detail = (root / 'server.log').read_text()[-2500:]
                        if original.password:
                            detail = detail.replace(urllib.parse.unquote(original.password), '<redacted>')
                        raise RuntimeError('Isolated Studio exited before becoming ready: ' + detail)
                    try:
                        request('/healthz')
                        return child
                    except OSError:
                        time.sleep(.05)
                child.terminate()
                child.wait(timeout=10)
                raise RuntimeError('Isolated Studio did not become ready')

            jar = http.cookiejar.CookieJar()
            client = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                urllib.request.HTTPCookieProcessor(jar))
            csrf = None

            def request(path, body=None, method=None, *, allowed=(200, 204), extra=None, use_client=None):
                headers = {'Origin': origin}
                if csrf:
                    headers['X-Foundry-CSRF'] = csrf
                if body is not None:
                    headers['Content-Type'] = 'application/json'
                headers.update(extra or {})
                req = urllib.request.Request(origin + path,
                    None if body is None else json.dumps(body).encode(), headers,
                    method=method or ('POST' if body is not None else 'GET'))
                try:
                    response = (use_client or client).open(req, timeout=15)
                except urllib.error.HTTPError as error:
                    response = error
                data = response.read()
                assert response.status in allowed, (path, response.status, data[:300])
                return json.loads(data) if data else None

            process = start()
            if args.browser_fixture:
                metadata = {'origin': origin, 'setupToken': setup_token,
                    'password': password, 'pid': process.pid, 'database': database}
                args.browser_fixture.write_text(json.dumps(metadata))
                args.browser_fixture.chmod(0o600)
                print(json.dumps({'fixture': str(args.browser_fixture), 'origin': origin}), flush=True)
                control = args.browser_fixture.with_suffix('.control')
                while process.poll() is None:
                    if control.exists():
                        action = control.read_text().strip()
                        control.unlink()
                        if action == 'stop':
                            return
                        if action == 'restart':
                            process.terminate()
                            process.wait(timeout=15)
                            process = start()
                            metadata = {**metadata, 'pid': process.pid}
                            args.browser_fixture.write_text(json.dumps(metadata))
                    time.sleep(.2)
                raise RuntimeError('Browser fixture process exited')
            options = request('/auth/config')
            assert options.get('local', {}).get('enabled'), 'No production local-auth path'
            assert options['local']['setupRequired'] is True
            assert options['providers'] == [], 'Standalone setup advertised an external provider'
            checks.append('local setup available without external providers')
            request('/auth/local/setup', {'setupToken': setup_token, 'name': 'Local owner', 'username': 'owner', 'password': password}, allowed=(403,), extra={'Origin': 'https://other.invalid'})
            request('/auth/local/setup', {'setupToken': setup_token, 'name': 'Local owner', 'username': 'owner', 'password': password}, allowed=(403,), extra={'Host': 'other.invalid'})
            request('/auth/local/setup', {'setupToken': 'incorrect', 'name': 'Local owner',
                'username': 'owner', 'password': password}, allowed=(401,))
            request('/auth/local/setup', {'setupToken': setup_token, 'name': 'Local owner',
                'username': 'owner', 'password': password}, allowed=(200, 201))
            session = request('/auth/session')
            csrf = session['csrfToken']
            actor = session['user']['id']
            assert len(session['organizations']) == 1
            org = session['organizations'][0]['id']
            assert request('/auth/config')['local']['setupRequired'] is False
            request('/auth/local/setup', {'setupToken': setup_token, 'name': 'Other owner',
                'username': 'other', 'password': password}, allowed=(409,))
            checks.append('one-time setup and normal opaque session')
            # A local credential must not inherit the legacy NULL-subject bypass.
            ungranted = str(uuid.uuid4())
            sql(f"INSERT INTO organizations(id,name,slug) VALUES('{ungranted}','Ungrantable','ungranted-{ungranted}'); INSERT INTO memberships(org_id,user_id) VALUES('{ungranted}','{actor}')")
            assert sql(f"SELECT authz_member_valid('{ungranted}','{actor}')") == 'f'
            sql(f"UPDATE local_auth_grants SET active=false WHERE user_id='{actor}' AND org_id='{org}'")
            assert request('/auth/session')['organizations'] == []
            sql(f"UPDATE local_auth_grants SET active=true WHERE user_id='{actor}' AND org_id='{org}'")
            checks.append('ungranted and revoked local organizations denied before federation linkage')
            thread = request('/api/v1/threads', {'orgId': org, 'idea': 'Offline draft',
                'operationId': str(uuid.uuid4())})
            thread_id = thread['id']
            changed = request(f'/api/v1/threads/{thread_id}/commands', {
                'action': 'metadata', 'payload': {'title': 'Offline edited draft'},
                'operationId': str(uuid.uuid4()), 'expectedVersion': thread['version']})
            assert 'Offline edited draft' in json.dumps(changed)
            request(f'/api/v1/threads/{thread_id}/commands', {'action': 'metadata',
                'payload': {'title': 'Blocked edit'}, 'operationId': str(uuid.uuid4())},
                allowed=(403,), extra={'X-Foundry-CSRF': 'wrong'})
            checks.append('create/edit and CSRF rejection through real workspace routes')
            assert request('/auth/local/account')['username'] == 'owner'
            second = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
            request('/auth/local/login', {'username': 'owner', 'password': password}, use_client=second)
            request('/auth/local/account', {'username': 'owner', 'password': password,
                'currentPassword': 'incorrect-current-password'}, method='PUT', allowed=(401,))
            occupied = str(uuid.uuid4())
            sql(f"INSERT INTO users(id,name) VALUES('{occupied}','Other local account'); INSERT INTO local_credentials(user_id,username,password_hash) SELECT '{occupied}','occupied',password_hash FROM local_credentials WHERE user_id='{actor}'")
            request('/auth/local/account', {'username': 'occupied', 'password': password,
                'currentPassword': password}, method='PUT', allowed=(400,))
            new_password = secrets.token_urlsafe(24)
            request('/auth/local/account', {'username': 'owner', 'password': new_password,
                'currentPassword': password}, method='PUT')
            password = new_password
            assert request('/auth/session')['user']['id'] == actor
            request('/auth/session', allowed=(401,), use_client=second)
            checks.append('credential update checks current password, rejects handle changes, and revokes other sessions')
            # Optional identity linkage must never remove standalone authority.
            identity = str(uuid.uuid4())
            sql(f"INSERT INTO federation_identities(id,provider,issuer,subject,user_id,active) VALUES('{identity}','optional','https://offline.invalid','subject','{actor}',false)")
            assert request('/auth/session')['organizations'][0]['id'] == org
            foreign_org = str(uuid.uuid4())
            sql(f"INSERT INTO organizations(id,name,slug) VALUES('{foreign_org}','External team','external-{foreign_org}'); INSERT INTO memberships(org_id,user_id) VALUES('{foreign_org}','{actor}')")
            assert sql(f"SELECT authz_member_valid('{foreign_org}','{actor}')") == 'f'
            assert len(request('/auth/session')['organizations']) == 1
            checks.append('local ownership survives optional identity revocation without reviving other organizations')
            process.terminate()
            process.wait(timeout=15)
            process = start()
            request('/auth/logout', {}, allowed=(200,))
            csrf = None
            request('/auth/local/login', {'username': 'owner', 'password': 'incorrect-password'}, allowed=(401,))
            request('/auth/local/login', {'username': 'owner', 'password': password})
            session = request('/auth/session')
            assert session['user']['id'] == actor
            csrf = session['csrfToken']
            assert 'Offline edited draft' in json.dumps(request(f'/api/v1/threads/{thread_id}'))
            checks.append('restart, fresh local sign-in, same actor and durable work')
            sql(f"UPDATE memberships SET active=false WHERE user_id='{actor}' AND org_id='{org}'")
            request(f'/api/v1/threads/{thread_id}', allowed=(403,))
            request('/auth/logout', {})
            csrf = None
            request('/auth/local/login', {'username': 'owner', 'password': password})
            assert request('/auth/session')['organizations'] == []
            sql(f"UPDATE local_credentials SET active=false WHERE user_id='{actor}'")
            request('/auth/session', allowed=(401,))
            checks.append('membership and credential revocation remain effective')
            if args.run_rust_regression:
                test_env = {**os.environ, 'TEST_DATABASE_URL': database_url,
                    'CARGO_TARGET_DIR': str(args.binary.resolve().parents[1])}
                subprocess.run(['cargo', 'test', '--locked', '--manifest-path',
                    str(Path(__file__).resolve().parents[1] / 'Cargo.toml'),
                    'auth::local::tests::postgres_local_rotation_rejects_previously_verified_password',
                    '--', '--ignored', '--test-threads=1'], env=test_env, check=True)
                checks.append('stale pre-rotation password verification cannot mint a session')
            print(json.dumps({'status': 'PASS', 'checks': checks, 'external_auth': 'unconfigured; outbound proxies unreachable'}, indent=2))
    finally:
        if process is not None and process.poll() is None:
            process.terminate()
            process.wait(timeout=15)
        sql(f'DROP DATABASE {database} WITH (FORCE)', original.path.lstrip('/'))


if __name__ == '__main__':
    main()
