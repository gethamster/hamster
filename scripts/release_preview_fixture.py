#!/usr/bin/env python3
"""Seed one release-owned HTTP fixture through the existing authorized Access API.

Usage: release_preview_fixture.py PRIVATE_CONFIG PRIVATE_STATE
Dependencies: grpcio==1.75.1 grpcio-tools==1.75.1 (existing OpenShell protos).
PRIVATE_CONFIG names a trusted, renewable bearer JSON file containing
access_token and expires_at. No credentials enter stdout or the state receipt.
"""
import contextlib
import hashlib
import importlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
import time
import urllib.parse
import uuid


def require(condition, message):
    if not condition:
        raise ValueError(message)


def private_json(path):
    path = Path(path)
    require(path.is_absolute(), 'Private paths must be absolute')
    require(all(not part.is_symlink() for part in (path, *path.parents)), 'Linked private path')
    flags = os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0) | getattr(os, 'O_NONBLOCK', 0)
    with os.fdopen(os.open(path, flags)) as stream:
        info = os.fstat(stream.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
                and info.st_mode & 0o077 == 0 and info.st_size <= 65536,
                'Private input must be a bounded owner-only regular file')
        value = json.load(stream)
    require(isinstance(value, dict), 'Private input must be an object')
    return value


def save(path, value):
    path = Path(path)
    require(path.is_absolute() and path.parent.is_dir(), 'State parent must already exist')
    require(all(not part.is_symlink() for part in (path, *path.parents)), 'Linked state path')
    if path.exists():
        private_json(path)
    with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        try:
            os.chmod(temporary, 0o600)
            json.dump(value, stream, sort_keys=True)
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(temporary, path)
            directory = os.open(path.parent, os.O_RDONLY | getattr(os, 'O_DIRECTORY', 0))
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
        finally:
            temporary.unlink(missing_ok=True)


def configuration(value, now):
    fields = {'schema_version', 'release_id', 'manifest_digest', 'workflow_run_id', 'stage',
              'tenant_id', 'actor_id', 'organization_id', 'conversation_id', 'project_id',
              'endpoint', 'ca_file', 'bearer_file', 'workspace', 'workload_template',
              'workload_template_version', 'sandbox_image', 'expires_at'}
    require(fields <= set(value) <= fields | {'connect_address', 'purpose'} and value['schema_version'] == 1, 'Invalid fixture configuration')
    for key in ('actor_id', 'organization_id', 'conversation_id'):
        require(str(uuid.UUID(value[key])) == value[key] and uuid.UUID(value[key]).int,
                'Invalid fixture identity')
    for key in ('release_id', 'workflow_run_id', 'project_id'):
        require(isinstance(value[key], str) and re.fullmatch(r'[A-Za-z0-9._:/-]{1,128}', value[key]),
                'Invalid fixture scope')
    require(re.fullmatch(r'[a-z][a-z0-9-]{0,62}', value['tenant_id'])
            and value['workspace'] == value['tenant_id'], 'Fixture workspace differs from tenant')
    require(value['workload_template'] == 'system-agent'
            and re.fullmatch(r'[1-9][0-9]*', value['workload_template_version']),
            'Invalid enrolled workload template')
    require(re.fullmatch(r'[A-Za-z0-9._:/-]+@sha256:[0-9a-f]{64}', value['sandbox_image']),
            'Fixture requires the enrolled immutable guest image')
    require(re.fullmatch(r'[0-9a-f]{64}', value['manifest_digest'])
            and (value['stage'] in ('developer-preview', 'early-release')
                 or value['stage'] == 'general-release' and value.get('purpose') == 'baseline_repair'), 'Invalid release stage')
    require('purpose' not in value or value['stage'] == 'general-release'
            and value['purpose'] == 'baseline_repair', 'Invalid fixture purpose')
    require(type(value['expires_at']) is int and now < value['expires_at'] <= now + 7200,
            'Fixture expiry must be within two hours')
    endpoint = urllib.parse.urlsplit(value['endpoint'])
    require(endpoint.scheme == 'https' and endpoint.hostname and not endpoint.username
            and not endpoint.password and endpoint.path in ('', '/')
            and not endpoint.query and not endpoint.fragment, 'Access endpoint must be a TLS origin')
    if 'connect_address' in value:
        require(re.fullmatch(r'127\.0\.0\.1:[0-9]{1,5}', value['connect_address'])
                and 0 < int(value['connect_address'].rsplit(':', 1)[1]) <= 65535,
                'Forwarded connection must be an explicit loopback port')
    for key in ('ca_file', 'bearer_file'):
        require(Path(value[key]).is_absolute(), 'Credential and CA paths must be absolute')
    return dict(value)


def intent(config):
    scope = {key: config[key] for key in config if key not in ('bearer_file', 'ca_file', 'connect_address')}
    digest = hashlib.sha256(json.dumps(scope, sort_keys=True).encode()).hexdigest()
    sandbox_name = 's' + digest[:18]
    request_digest = hashlib.sha256(json.dumps(
        {'scope': scope, 'sandbox_name': sandbox_name}, sort_keys=True).encode()).hexdigest()
    return dict(schema_version=1, phase='creating', scope=scope,
                create_request_id=str(uuid.UUID(request_digest[:32])),
                conversation_id=config['conversation_id'], sandbox_name=sandbox_name,
                port=8080, body_marker='release-preview-' + digest[:32])


def metadata(config, operation, now):
    token = private_json(config['bearer_file'])
    require(set(token) == {'access_token', 'expires_at'}
            and type(token['expires_at']) is int and now + 10 < token['expires_at'] <= now + 300,
            'Trusted bearer is expired or exceeds the five-minute lifetime')
    require(isinstance(token['access_token'], str) and 16 <= len(token['access_token']) <= 16384
            and not any(c.isspace() for c in token['access_token']), 'Invalid trusted bearer')
    return [('authorization', 'Bearer ' + token['access_token']),
            ('x-studio-actor-id', config['actor_id']),
            ('x-studio-organization-id', config['organization_id']),
            ('x-studio-conversation-id', config['conversation_id']),
            ('x-studio-operation-id', operation)]


def server_code(marker, expires_at):
    return '\n'.join([
        'import http.server,time',
        'class Handler(http.server.BaseHTTPRequestHandler):',
        ' def do_GET(self):',
        f'  body={marker.encode()!r}',
        '  self.send_response(200);self.send_header("Content-Type","text/plain; charset=utf-8")',
        '  self.send_header("Content-Length",str(len(body)));self.end_headers();self.wfile.write(body)',
        ' def log_message(self,*args): pass',
        'server=http.server.HTTPServer(("127.0.0.1",8080),Handler)',
        'server.timeout=1',
        f'while time.time() < {expires_at}: server.handle_request()',
        'server.server_close()',
    ])


@contextlib.contextmanager
def protocol():
    from grpc_tools import protoc
    import grpc_tools
    source = Path(__file__).resolve().parents[1] / 'packages/sandbox-access/proto'
    with tempfile.TemporaryDirectory(prefix='release-preview-proto-') as directory:
        require(protoc.main(['protoc', '-I' + str(source),
            '-I' + str(Path(grpc_tools.__file__).parent / '_proto'), '--python_out=' + directory,
            '--grpc_python_out=' + directory,
            *[str(source / name) for name in ('options.proto', 'datamodel.proto', 'sandbox.proto', 'openshell.proto')]]) == 0,
            'Could not compile the pinned OpenShell protocol')
        sys.path.insert(0, directory)
        try:
            yield importlib.import_module('openshell_pb2'), importlib.import_module('openshell_pb2_grpc')
        finally:
            sys.path.remove(directory)


def request(messages, config, record):
    return messages.CreateSandboxRequest(
        workspace_scope={'workspace': config['workspace']}, name=record['sandbox_name'],
        workload_template=config['workload_template'], request_id=record['create_request_id'],
        labels={'system.horde.sh/conversation': config['conversation_id']},
        spec={'policy': {'version': 1}, 'command': ['/usr/bin/python3', '-c',
              server_code(record['body_marker'], config['expires_at'])], 'tty': False})


def verify(sandbox, config, record):
    meta = sandbox.metadata
    require(str(uuid.UUID(meta.id)) == meta.id and uuid.UUID(meta.id).int, 'Invalid sandbox UUID')
    require(meta.name == record['sandbox_name'] and meta.workspace == config['workspace']
            and not meta.HasField('deletion_time')
            and meta.labels.get('system.horde.sh/conversation') == config['conversation_id'],
            'Sandbox ownership does not match release intent')
    require(sandbox.spec.template.image == config['sandbox_image']
            and sandbox.created_from_workload_template.name == config['workload_template']
            and sandbox.created_from_workload_template.resource_version == config['workload_template_version'],
            'Sandbox guest or template differs from enrollment')
    require(record.get('sandbox_id', meta.id) == meta.id, 'Release sandbox was replaced')
    require(list(sandbox.spec.command) == ['/usr/bin/python3', '-c',
            server_code(record['body_marker'], config['expires_at'])]
            and sandbox.spec.policy.version == 1 and not sandbox.spec.policy.network_policies,
            'Release fixture command or deny-all network intent changed')
    return meta.id


def probe(config, record, messages, stub, now):
    frames = iter([
        messages.TcpForwardFrame(init=messages.TcpForwardInit(
            sandbox=record['sandbox_name'], workspace=config['workspace'],
            tcp=messages.TcpRelayTarget(host='127.0.0.1', port=record['port']))),
        messages.TcpForwardFrame(data=b'GET / HTTP/1.0\r\nHost: localhost\r\n\r\n'),
    ])
    headers = metadata(config, str(uuid.uuid4()), now)
    headers.append(('x-openshell-sandbox-id', record['sandbox_id']))
    output = bytearray()
    stream = stub.ForwardTcp(frames, metadata=headers, timeout=15)
    try:
        for frame in stream:
            require(frame.WhichOneof('payload') == 'data', 'Unexpected preview response frame')
            output.extend(frame.data)
            require(len(output) <= 16384, 'Fixture response exceeds bound')
    finally:
        stream.cancel()
    head, separator, body = bytes(output).partition(b'\r\n\r\n')
    require(separator and head.split(b'\r\n', 1)[0] == b'HTTP/1.0 200 OK'
            and body == record['body_marker'].encode(), 'Fixture HTTP marker was not served')


def seed(config, state_path, messages, stub, now=time.time, sleep=time.sleep):
    import grpc
    expected = intent(config)
    record = private_json(state_path) if Path(state_path).exists() else expected
    require(all(record.get(key) == value for key, value in expected.items() if key != 'phase')
            and record.get('phase') in ('creating', 'waiting', 'ready'), 'Fixture intent changed')
    require(record['phase'] == 'creating' or isinstance(record.get('sandbox_id'), str),
            'Persisted sandbox identity is missing')
    if not Path(state_path).exists():
        save(state_path, record)  # Durable before any remote mutation.
    if record['phase'] == 'creating':
        recovered = False
        try:
            response = stub.CreateSandbox(request(messages, config, record),
                metadata=metadata(config, record['create_request_id'], now()), timeout=750)
        except grpc.RpcError as create_error:
            try:
                response = stub.GetSandbox(messages.GetSandboxRequest(
                    name=record['sandbox_name'], workspace_scope={'workspace': config['workspace']}),
                    metadata=metadata(config, str(uuid.uuid4()), now()), timeout=30)
            except grpc.RpcError as lookup_error:
                raise create_error from lookup_error
            recovered = True
        sandbox_id = verify(response.sandbox, config, record)
        record = {**record, 'sandbox_id': sandbox_id, 'phase': 'waiting',
                  'create_request_succeeded': not recovered,
                  'creation_recovered_by_lookup': recovered}
        save(state_path, record)
    deadline = min(now() + 720, config['expires_at'])
    while now() < deadline:
        response = stub.GetSandbox(messages.GetSandboxRequest(
            name=record['sandbox_name'], workspace_scope={'workspace': config['workspace']}),
            metadata=metadata(config, str(uuid.uuid4()), now()), timeout=30)
        verify(response.sandbox, config, record)
        phase = response.sandbox.status.phase
        require(phase not in (3, 4, 7, 9, 12), 'Release preview sandbox stopped or failed')
        if phase == messages.SANDBOX_PHASE_READY:
            probe(config, record, messages, stub, now())
            result = {**record, 'phase': 'ready'}
            save(state_path, result)
            return result
        sleep(2)
    raise ValueError('Release preview sandbox did not become ready within twelve minutes')


def main():
    require(len(sys.argv) == 3, __doc__.splitlines()[2])
    config = configuration(private_json(Path(sys.argv[1]).absolute()), time.time())
    state_path = Path(sys.argv[2]).absolute()
    import grpc
    # Only the reviewed CA is trusted. No plaintext transport, proxy or TLS override.
    endpoint = urllib.parse.urlsplit(config['endpoint'])
    ca = Path(config['ca_file']).read_bytes()
    require(0 < len(ca) <= 1024 * 1024, 'Invalid Access CA bundle')
    with protocol() as (messages, clients):
        options = [('grpc.enable_http_proxy', 0)]
        if config.get('connect_address'):
            options.extend([('grpc.ssl_target_name_override', endpoint.hostname),
                            ('grpc.default_authority', endpoint.netloc)])
        with grpc.secure_channel(config.get('connect_address', endpoint.netloc), grpc.ssl_channel_credentials(ca),
                options=options) as channel:
            result = seed(config, state_path, messages, clients.OpenShellStub(channel))
    print(json.dumps({key: result[key] for key in
          ('conversation_id', 'sandbox_name', 'sandbox_id', 'create_request_id', 'port', 'body_marker',
           'create_request_succeeded', 'creation_recovered_by_lookup') if key in result}))


if __name__ == '__main__':
    try:
        main()
    except Exception:
        # gRPC errors and malformed private JSON can contain private response data.
        print('Release preview fixture failed; preserve its private state and inspect scoped diagnostics.', file=sys.stderr)
        raise SystemExit(1)
