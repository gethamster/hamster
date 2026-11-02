#!/usr/bin/env python3
"""Mint a bounded fixture bearer on an enrolled native guest, without exporting secrets.

Run as the guest operator with a private expected-identity JSON file. The caller
owns release enrollment/SSH authorization. This helper verifies that the current
native host is the exact expected tenant, VM, installation, release and digest.
OAuth/JWT rules mirror packages/identity/src/{service,oidc,lib}.rs. Requires
the existing OpenSSL 3 executable; creates no identity/grant.
"""
import base64
import ipaddress
import json
import os
from pathlib import Path
import pwd
import re
import ssl
import stat
import subprocess
import sys
import tempfile
import uuid
import time
import urllib.parse
import urllib.request

MAX_RESPONSE = 1024 * 1024
OPENSSL = "/usr/bin/openssl"
USER_AGENT = 'System-Release-Qualification/1.0'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, 'Duplicate JSON field')
        result[key] = value
    return result


def read_file(path, *, owners, private=True, maximum=65536):
    path = Path(path)
    require(path.is_absolute() and '..' not in path.parts, 'Invalid local path')
    require(all(not item.is_symlink() for item in (path, *path.parents)), 'Linked local path')
    descriptor = os.open(path, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0) | getattr(os, 'O_NONBLOCK', 0))
    with os.fdopen(descriptor, 'rb') as stream:
        metadata = os.fstat(stream.fileno())
        require(stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1
                and metadata.st_uid in owners and 0 < metadata.st_size <= maximum
                and metadata.st_mode & (0o077 if private else 0o022) == 0,
                'Untrusted local file')
        value = stream.read(maximum + 1)
    require(len(value) <= maximum, 'Oversized local file')
    return value


def read_json(path, **options):
    value = json.loads(read_file(path, **options), object_pairs_hook=unique)
    require(isinstance(value, dict), 'Expected JSON object')
    return value


def origin(value):
    url = urllib.parse.urlsplit(value)
    try:
        loopback = url.hostname == 'localhost' or ipaddress.ip_address(url.hostname).is_loopback
    except ValueError:
        loopback = False
    require(url.hostname and (url.scheme == 'https' or url.scheme == 'http' and loopback)
            and not url.username and not url.password and not url.query and not url.fragment,
            'Invalid issuer origin')
    require(url.path in ('', '/'), 'Issuer must be an origin')
    return (url.scheme, url.hostname.lower(), url.port or (443 if url.scheme == 'https' else 80))


def endpoint(value, issuer):
    url = urllib.parse.urlsplit(value)
    require((url.scheme, (url.hostname or '').lower(), url.port or (443 if url.scheme == 'https' else 80)) == origin(issuer)
            and not url.username and not url.password and not url.fragment,
            'OIDC endpoint escaped trusted issuer')
    return value


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args, **_kwargs):
        raise ValueError('OIDC redirect refused')


class Http:
    def __init__(self, ca=None):
        context = ssl.create_default_context()
        if ca:
            require(b'PRIVATE KEY' not in ca, 'Invalid issuer certificate')
            context.load_verify_locations(cadata=ca.decode('ascii'))
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect(),
                                                  urllib.request.HTTPSHandler(context=context))

    def json(self, url, form=None, client=None):
        headers = {'Accept': 'application/json', 'User-Agent': USER_AGENT}
        if client:
            encoded = ':'.join(urllib.parse.quote_plus(value, safe='') for value in client)
            headers['Authorization'] = 'Basic ' + base64.b64encode(encoded.encode()).decode()
        body = None if form is None else urllib.parse.urlencode(form).encode()
        if body is not None:
            headers['Content-Type'] = 'application/x-www-form-urlencoded'
        request = urllib.request.Request(url, data=body, headers=headers)
        with self.opener.open(request, timeout=5) as response:
            require(response.status == 200, 'OIDC request failed')
            raw = response.read(MAX_RESPONSE + 1)
        require(len(raw) <= MAX_RESPONSE, 'OIDC response too large')
        value = json.loads(raw, object_pairs_hook=unique)
        require(isinstance(value, dict), 'Invalid OIDC response')
        return value


def decode64(value):
    require(isinstance(value, str) and re.fullmatch(r'[A-Za-z0-9_-]+', value), 'Invalid token encoding')
    return base64.urlsafe_b64decode(value + '=' * (-len(value) % 4))


def verify_token(token, keys, config, now):
    require(isinstance(token, str) and len(token) <= 16384 and len(token.split('.')) == 3,
            'Invalid access token')
    head, body, signature = token.split('.')
    header = json.loads(decode64(head), object_pairs_hook=unique)
    require(header.get('alg') == 'EdDSA' and isinstance(header.get('kid'), str)
            and 0 < len(header['kid']) <= 256 and not any(c.isspace() for c in header['kid']), 'Unsupported signing key')
    matches = [key for key in keys.get('keys', []) if key.get('kid') == header['kid']]
    require(len(matches) == 1, 'Missing or ambiguous signing key')
    key = matches[0]
    require(key.get('kty') == 'OKP' and key.get('crv') == 'Ed25519'
            and key.get('alg', 'EdDSA') == 'EdDSA' and key.get('use', 'sig') == 'sig'
            and ('key_ops' not in key or isinstance(key['key_ops'], list) and 'verify' in key['key_ops']), 'Untrusted signing key')
    public_key = decode64(key['x'])
    require(len(public_key) == 32, 'Invalid Ed25519 public key')
    with tempfile.TemporaryDirectory(prefix='release-identity-verify-') as directory:
        paths = [Path(directory) / name for name in ('key.der', 'signature', 'signed')]
        for path, data in zip(paths, (bytes.fromhex('302a300506032b6570032100') + public_key,
                                     decode64(signature), (head + '.' + body).encode())):
            with path.open('xb') as output:
                os.chmod(path, 0o600)
                output.write(data)
        verified = subprocess.run([OPENSSL, 'pkeyutl', '-verify', '-pubin', '-keyform', 'DER',
                                   '-inkey', str(paths[0]), '-sigfile', str(paths[1]), '-rawin', '-in', str(paths[2])],
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
        require(verified.returncode == 0, 'Invalid access token signature')
    claims = json.loads(decode64(body), object_pairs_hook=unique)
    audience = claims.get('aud')
    require(claims.get('iss') == config['issuer'] and claims.get('sub') == config['subject']
            and (audience == config['audience'] or isinstance(audience, list) and config['audience'] in audience)
            and isinstance(claims.get('jti'), str) and 0 < len(claims['jti']) <= 2048
            and not any(c.isspace() for c in claims['jti']), 'Access token authority mismatch')
    issued, expires = claims.get('iat'), claims.get('exp')
    require(type(issued) is int and type(expires) is int and issued <= now < expires
            and 0 < expires - issued <= config['max_lifetime_seconds'] <= 300
            and ('nbf' not in claims or type(claims['nbf']) is int and claims['nbf'] <= now),
            'Access token lifetime exceeds policy')
    return expires


def mint(config, read, now, http=None):
    required = {'issuer', 'subject', 'audience', 'client_id', 'client_secret_file',
                'introspection_client_id', 'introspection_client_secret_file', 'scopes'}
    require(required <= set(config) <= required | {'max_lifetime_seconds', 'issuer_ca_file'}, 'Invalid service identity')
    config = dict(config, max_lifetime_seconds=config.get('max_lifetime_seconds', 300))
    origin(config['issuer'])
    require(all(isinstance(config[key], str) and 0 < len(config[key]) <= 2048
                and not any(c.isspace() for c in config[key])
                for key in ('subject', 'audience', 'client_id', 'introspection_client_id'))
            and isinstance(config['scopes'], list) and 0 < len(config['scopes']) <= 32
            and all(isinstance(scope, str) and scope and not any(c.isspace() for c in scope) for scope in config['scopes'])
            and type(config['max_lifetime_seconds']) is int and 1 <= config['max_lifetime_seconds'] <= 300,
            'Invalid service identity authority')
    http = http or Http(read(config['issuer_ca_file']) if config.get('issuer_ca_file') else None)
    metadata = http.json(config['issuer'].rstrip('/') + '/.well-known/openid-configuration')
    require(metadata.get('issuer') == config['issuer'], 'OIDC issuer changed')
    token_endpoint, introspection, jwks = [endpoint(metadata[name], config['issuer']) for name in
                                          ('token_endpoint', 'introspection_endpoint', 'jwks_uri')]
    keys = http.json(jwks)
    secret = read(config['client_secret_file']).decode().strip()
    require(secret, 'Missing service credential')
    response = http.json(token_endpoint, {'grant_type': 'client_credentials', 'scope': ' '.join(config['scopes'])},
                         (config['client_id'], secret))
    require(str(response.get('token_type', '')).lower() == 'bearer'
            and ('scope' not in response or set(response['scope'].split()) <= set(config['scopes'])),
            'OAuth grant changed authority')
    token = response.get('access_token')
    expiry = verify_token(token, keys, config, now())
    status = http.json(introspection, {'token': token, 'token_type_hint': 'access_token'},
                       (config['introspection_client_id'], read(config['introspection_client_secret_file']).decode().strip()))
    require(status.get('active') is True and status.get('sub') == config['subject'], 'OAuth credential is inactive')
    require(now() + 10 < expiry <= now() + 300, 'Bearer is not fresh enough')
    return {'access_token': token, 'expires_at': expiry}


def expected_identity(expected):
    fields = {'schema_version', 'tenant_id', 'instance_id', 'installation_id', 'stage', 'manifest_digest', 'release_id'}
    require(fields <= set(expected) <= fields | {'purpose'} and expected['schema_version'] == 1,
            'Invalid expected installation')
    require(str(uuid.UUID(expected['installation_id'])) == expected['installation_id'] and uuid.UUID(expected['installation_id']).int, 'Invalid installation UUID')
    require(re.fullmatch(r'[a-z][a-z0-9-]{0,62}', expected['tenant_id'])
            and re.fullmatch(r'[0-9]+', expected['instance_id'])
            and re.fullmatch(r'[0-9a-f-]{36}', expected['installation_id'])
            and re.fullmatch(r'[a-f0-9]{64}', expected['manifest_digest'])
            and expected.get('purpose', 'release_qualification') in ('release_qualification', 'baseline_repair')
            and (expected['stage'] in ('developer-preview', 'early-release')
                 or expected['stage'] == 'general-release' and expected.get('purpose') == 'baseline_repair')
            and re.fullmatch(r'[A-Za-z0-9._-]{1,128}', expected['release_id']), 'Invalid expected identity')


def verified_host(expected, host, selection, installation, instance, health):
    expected_identity(expected)
    current = selection.get('current') or {}
    require(host.get('tenant_id') == expected['tenant_id'] and host.get('general_release_only') is not True
            and installation.strip() == expected['installation_id'] and instance.strip() == expected['instance_id']
            and selection.get('track') == current.get('track') == expected['stage']
            and current.get('manifest_digest') == expected['manifest_digest']
            and current.get('release_id') == expected['release_id'] and not selection.get('pins')
            and health.get('tenant_id') == expected['tenant_id'] and health.get('installation_id') == expected['installation_id']
            and health.get('healthy') is True and health.get('services')
            and all(service.get('healthy') is True for service in health['services'].values()),
            'Guest installation differs from enrolled release test')


def guest_identity(expected, *, host_path=Path('/etc/system/host.json'), now=lambda: int(time.time())):
    require(os.geteuid() == 0, 'Guest operator privileges required')
    owners = {0, pwd.getpwnam('system').pw_uid}
    read = lambda path, **kw: read_file(path, owners=owners, **kw)
    host = read_json(host_path, owners={0})
    state = Path(host['state_dir'])
    selection_path = state / 'updates/selection.json'
    selection_raw = read(selection_path, private=False, maximum=16 * 1024 * 1024)
    selection = json.loads(selection_raw, object_pairs_hook=unique)
    for name in ('journal.json', 'reader-journal.json', 'quiesced.json'):
        require(not (state / 'updates' / name).exists(), 'Guest update or maintenance is active')
    request = urllib.request.Request('http://metadata.google.internal/computeMetadata/v1/instance/id', headers={'Metadata-Flavor': 'Google'})
    with urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect()).open(request, timeout=5) as response:
        instance = response.read(128).decode()
    status = subprocess.run(['/usr/local/bin/system', 'host', 'status', '--config', str(host_path)],
                            check=True, capture_output=True, timeout=60)
    health = json.loads(status.stdout, object_pairs_hook=unique)
    verified_host(expected, host, selection, read(state / 'installation-id', private=False).decode(), instance, health)
    backend = read_json(state / 'config/studio-identity/backend.json', owners=owners)
    identity_path = Path(backend['SYSTEM_RUNTIME_IDENTITY_FILE'])
    require(identity_path.parent == state / 'config/studio-identity', 'Runtime identity escaped guest state')
    config = read_json(identity_path, owners=owners)
    require(config.get('issuer') == host.get('public_origin'), 'Runtime issuer differs from tenant origin')
    token = mint(config, read, now)
    require(read(selection_path, private=False, maximum=16 * 1024 * 1024) == selection_raw
            and all(not (state / 'updates' / name).exists() for name in ('journal.json', 'reader-journal.json', 'quiesced.json')),
            'Guest release changed during credential acquisition')
    # Native catalog revisions without an Access enrollment emit only the bearer;
    # the caller must supply its already-verified operator endpoint/template data.
    catalog = read_json(state / 'host-catalog.json', owners=owners, private=False, maximum=16 * 1024 * 1024)
    environment = catalog.get('profile', {}).get('services', {}).get('agent', {}).get('environment', {})
    fields = {'endpoint': 'SYSTEM_AGENT_OPENSHELL_ENDPOINT', 'ca_file': 'SYSTEM_AGENT_OPENSHELL_CA_FILE',
              'workspace': 'SYSTEM_AGENT_OPENSHELL_WORKSPACE', 'workload_template': 'SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE',
              'workload_template_version': 'SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION', 'sandbox_image': 'SYSTEM_AGENT_OPENSHELL_IMAGE'}
    if all(name in environment for name in fields.values()):
        access = {key: environment[name] for key, name in fields.items()}
        require(origin(access['endpoint'])[0] == 'https' and access['workspace'] == expected['tenant_id']
                and access['workload_template'] == 'system-agent'
                and re.fullmatch(r'[1-9][0-9]*', access['workload_template_version'])
                and re.fullmatch(r'[^\s]+@sha256:[0-9a-f]{64}', access['sandbox_image']), 'Invalid installed Access enrollment')
        access['ca_pem'] = read(access.pop('ca_file'), private=False, maximum=1024 * 1024).decode('ascii')
        require('-----BEGIN CERTIFICATE-----' in access['ca_pem'] and 'PRIVATE KEY' not in access['ca_pem'], 'Invalid Access certificate')
        token['access'] = access
    return token


def main():
    try:
        require(len(sys.argv) == 2, 'Expected private input file')
        expected = read_json(Path(sys.argv[1]), owners={os.geteuid()})
        print(json.dumps(guest_identity(expected), separators=(',', ':')))
    except Exception:
        print('Release fixture identity unavailable', file=sys.stderr)
        raise SystemExit(1) from None


if __name__ == '__main__':
    main()
