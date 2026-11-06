#!/usr/bin/env python3
"""Assemble signed native update metadata without rebuilding or promoting artifacts.

This producer preserves its input catalog and source identities. Qualification,
external signing, and release publication are separate operations.
"""
import argparse
import base64
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
from urllib.parse import urlsplit

from native_catalog import DROPPED_ARTIFACTS, DROPPED_SERVICES, validate_port_references

PREFIX = 'https://github.com/gethamster/system/releases/download/'
IDENTIFIER = re.compile(r'[A-Za-z0-9](?:[A-Za-z0-9._-]{0,126}[A-Za-z0-9])?\Z')
HEX = re.compile(r'[0-9a-f]+\Z')
MAX_MANIFEST = 2 * 1024 * 1024
MAX_ARTIFACT = 2 * 1024 * 1024 * 1024
PLATFORMS = {
    'darwin-arm64': {'os': 'darwin', 'architecture': 'arm64'},
    'linux-x86_64': {'os': 'linux', 'architecture': 'x86_64'},
}
APPLICATIONS = {'agent', 'clickstack', 'openshell', 'openshell-kata', 'releases', 'sandbox-access', 'sandbox-preview', 'signals', 'studio', 'system-helper', 'walgit'}
DEPENDENCIES = {'clickhouse', 'go', 'mongodb', 'native-tools', 'node', 'postgres', 'postgresql', 'rust', 'rustfs', 'zitadel'}
REQUIRED_SERVICES = {'agent', 'clickhouse', 'clickstack', 'clickstack-api', 'mongodb', 'postgres', 'releases', 'rustfs', 'signals', 'studio', 'walgit', 'identity'}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def identifier(value):
    return isinstance(value, str) and IDENTIFIER.fullmatch(value) is not None


def encode(value):
    """Canonical payload bytes; the signer must sign exactly these bytes."""
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=True, allow_nan=False).encode() + b'\n'


def load(path):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            require(key not in result, 'duplicate JSON key')
            result[key] = value
        return result
    p = Path(path)
    require(p.is_file() and not p.is_symlink(), 'JSON input must be a regular file')
    require(p.stat().st_size <= MAX_MANIFEST, 'JSON input exceeds size bound')
    return json.loads(p.read_bytes(), object_pairs_hook=unique,
                      parse_constant=lambda _: (_ for _ in ()).throw(ValueError('nonfinite JSON value')))


def digest(path):
    value = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def positive(value, limit):
    return type(value) is int and 0 < value <= limit


def flat_asset(name):
    return identifier(name) and name not in {'.', '..'}


def relative(name):
    return isinstance(name, str) and bool(name) and not name.startswith('/') and '\\' not in name and all(p not in {'', '.', '..'} for p in name.split('/')) and not any(ord(c) < 32 for c in name)


def validate_catalog(catalog, platform='darwin-arm64'):
    require(platform in PLATFORMS, 'unsupported native platform')
    require(isinstance(catalog, dict) and type(catalog.get('schemaVersion')) is int and catalog['schemaVersion'] == 1 and catalog.get('completeSystem') is True, 'complete schema-1 native catalog required')
    profile = catalog.get('profile', {})
    require(isinstance(profile, dict) and type(profile.get('schemaVersion')) is int and profile['schemaVersion'] == 1, 'native profile protocol must be 1')
    artifacts, services = profile.get('artifacts'), profile.get('services')
    require(isinstance(artifacts, dict) and 0 < len(artifacts) <= 64, 'native artifacts required')
    require(isinstance(services, dict) and REQUIRED_SERVICES.issubset(services) and len(services) <= 64, 'complete native service catalog required')
    require(not DROPPED_SERVICES & set(services) and not DROPPED_ARTIFACTS & set(artifacts), 'dropped Discovery/Run components cannot be published')
    require(isinstance(catalog.get('order'), list) and len(catalog['order']) == len(services) and set(catalog['order']) == set(services), 'native service order must include each service once')
    require('zitadel' in artifacts and services['identity'].get('artifact') == 'zitadel', 'dedicated native Zitadel artifact and identity service required')
    require(catalog['order'].index('postgres') < catalog['order'].index('identity') < catalog['order'].index('studio'), 'identity must start after PostgreSQL and before Studio')
    require('identity' in catalog.get('readiness', {}), 'identity readiness required')
    names = set()
    for name, artifact in artifacts.items():
        require(identifier(name) and isinstance(artifact, dict), 'invalid native artifact identity')
        archive = artifact.get('archive')
        require(flat_asset(archive) and archive not in names, 'native archive must have a unique flat filename')
        names.add(archive)
        require(artifact.get('platform') == PLATFORMS[platform], 'native archive platform differs from selected platform')
        require(isinstance(artifact.get('sha256'), str) and len(artifact['sha256']) == 64 and HEX.fullmatch(artifact['sha256']), 'invalid native archive checksum')
        require(isinstance(artifact.get('sourceCommit'), str) and len(artifact['sourceCommit']) == 40 and HEX.fullmatch(artifact['sourceCommit']), 'native archive requires exact source commit')
        require(positive(artifact.get('bytes'), MAX_ARTIFACT), 'invalid native archive byte length')
    for name, service in services.items():
        require(identifier(name) and isinstance(service, dict) and service.get('artifact') in artifacts, 'native service references missing artifact')
        require(relative(service.get('executable')), 'native service executable must be relative')
        arguments = service.get('arguments', [])
        require(isinstance(arguments, list) and all(isinstance(a, str) and '\0' not in a for a in arguments), 'invalid native service arguments')
    for file in catalog.get('files', []):
        require(isinstance(file, dict) and relative(file.get('path')) and isinstance(file.get('content'), str), 'invalid native configuration file')
    for init in catalog.get('initialise', []):
        require(isinstance(init, dict) and init.get('service') in services and relative(init.get('unlessExists')), 'invalid native initializer')
    readiness = catalog.get('readiness', {})
    require(isinstance(readiness, dict) and set(readiness).issubset(services), 'invalid native readiness service')
    require(len(encode(catalog)) <= MAX_MANIFEST, 'native catalog exceeds size bound')
    validate_port_references(catalog)
    return artifacts


def validate_ranges(ranges):
    require(isinstance(ranges, dict), 'schema ranges must be an object')
    for name, interval in ranges.items():
        require(identifier(name) and isinstance(interval, dict) and set(interval) == {'min', 'max'}, 'invalid schema range')
        low, high = interval['min'], interval['max']
        require(type(low) is int and type(high) is int and 0 <= low <= high <= 2**64 - 1, 'invalid schema range')


def verified_native_baseline(path, public_key, tools):
    """Use the existing SRE authority for Linux image and GCS schema validation."""
    require(path is not None and public_key is not None and tools is not None,
            'Linux metadata requires a signed native baseline, public key, and native tools directory')
    path, source = Path(path), Path(tools) / 'native_release.py'
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_MANIFEST,
            'native baseline must be a bounded regular envelope')
    require(source.is_file() and not source.is_symlink() and source.stat().st_size <= MAX_MANIFEST,
            'native tools must contain the existing SRE native_release.py')
    spec = importlib.util.spec_from_file_location('portable_native_authority', source)
    authority = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(authority)
    baseline = authority.verify(path.read_bytes(), public_key)
    require(baseline.get('image') is not None, 'native baseline lacks a qualified image')
    return baseline, authority.validate


def verified_darwin_baseline(path, public_key):
    """Authenticate the current signed Mac target before reusing its exact pins."""
    require(path is not None and public_key is not None, 'Mac baseline requires its signed envelope and public key')
    path = Path(path)
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_MANIFEST,
            'native baseline must be a bounded regular envelope')
    envelope = load(path)
    require(isinstance(envelope, dict) and set(envelope) == {'schema_version', 'key_id', 'payload', 'signature'}
            and envelope['schema_version'] == 1 and identifier(envelope['key_id']), 'invalid native baseline envelope')
    try:
        raw, signature = base64.b64decode(envelope['payload'], validate=True), base64.b64decode(envelope['signature'], validate=True)
    except (TypeError, ValueError) as error:
        raise ValueError('invalid native baseline encoding') from error
    with tempfile.TemporaryDirectory(prefix='system-baseline-verify-') as temp:
        payload, signed = Path(temp) / 'payload.json', Path(temp) / 'signature.der'
        payload.write_bytes(raw)
        signed.write_bytes(signature)
        result = subprocess.run(['openssl', 'dgst', '-sha256', '-verify', str(Path(public_key).resolve()),
                                 '-signature', str(signed), str(payload)], capture_output=True, check=False)
        require(result.returncode == 0, 'native baseline signature does not verify')
        baseline = load(payload)
    require(encode(baseline) == raw, 'native baseline payload is not canonical')
    require(baseline.get('platform') == 'darwin-arm64' and baseline.get('image') is None
            and positive(baseline.get('generation'), 2**64 - 1) and isinstance(baseline.get('artifacts'), dict),
            'Mac baseline platform or generation differs')
    return baseline


def r2_prefix(origin):
    parsed = urlsplit(origin)
    require(parsed.scheme == 'https' and parsed.hostname and not parsed.username and not parsed.password
            and parsed.path in ('', '/') and not parsed.query and not parsed.fragment,
            'release origin must be an HTTPS origin')
    return origin.rstrip('/') + '/releases/'


def relocated_pin(pin, origin):
    """Rebind verified historical bytes to their public mirror without changing identity."""
    parsed = urlsplit(pin['uri'])
    require(not parsed.query and not parsed.fragment and not parsed.username and not parsed.password,
            'invalid historical artifact location')
    if parsed.scheme == 'gs' and parsed.path.startswith('/releases/'):
        suffix = parsed.path[len('/releases/'):]
    elif parsed.scheme == 'https' and parsed.hostname == 'github.com' and '/releases/download/' in parsed.path:
        suffix = parsed.path.split('/releases/download/', 1)[1]
    elif pin['uri'].startswith(r2_prefix(origin)):
        return copy.deepcopy(pin)
    else:
        raise ValueError('historical artifact has no supported public mirror location')
    require(suffix and re.fullmatch(r'[A-Za-z0-9_./-]+', suffix)
            and all(part not in ('', '.', '..') for part in suffix.split('/')),
            'invalid historical artifact key')
    return {**copy.deepcopy(pin), 'uri': r2_prefix(origin) + suffix}


def build_payload(catalog, *, scope, release_id, generation, system_version,
                  asset_release=None, artifacts=None, artifact_overrides=None,
                  backward_compatible=False, schema_ranges=None, platform='darwin-arm64', native_baseline=None, release_origin=None):
    require(scope in {'local', 'standalone'}, 'invalid native installation scope')
    require(identifier(release_id) and identifier(system_version), 'invalid release identity')
    require(positive(generation, 2**64 - 1), 'invalid release generation')
    require(type(backward_compatible) is bool, 'explicit compatibility value required')
    require(native_baseline is None or asset_release is None, 'Archive locations derive from the signed baseline')
    asset_release = release_id if asset_release is None else asset_release
    require(identifier(asset_release), 'invalid asset release identity')
    catalog_artifacts = validate_catalog(catalog, platform)
    require(platform != 'linux-x86_64' or native_baseline is not None,
            'Linux metadata requires its verified native baseline')
    if native_baseline is not None:
        require(native_baseline.get('platform') == platform
                and (native_baseline.get('image') is not None) == (platform == 'linux-x86_64'),
                'native baseline platform or qualified image differs')
        require(generation > native_baseline['generation'], 'native generation must advance the signed baseline')
    prefix = r2_prefix(release_origin) if release_origin is not None else PREFIX
    if native_baseline is not None and release_origin is None:
        baseline_uri = native_baseline['catalog']['uri']
        if platform == 'linux-x86_64':
            require(baseline_uri.startswith('gs://') and '/releases/' in baseline_uri,
                    'Native baseline must select its artifact bucket')
            prefix = baseline_uri.split('/releases/', 1)[0] + '/releases/'
        else:
            # New Mac assets join the baseline's own release repository.
            require(re.fullmatch(r'https://github\.com/gethamster/[a-z0-9-]+/releases/download/[^/]+/[^/]+', baseline_uri),
                    'Mac baseline must select a System GitHub release')
            prefix = baseline_uri.split('/releases/download/', 1)[0] + '/releases/download/'
    overrides = {} if artifact_overrides is None else artifact_overrides
    require(isinstance(overrides, dict) and set(overrides).issubset(catalog_artifacts), 'unknown artifact override')
    ranges = {} if schema_ranges is None else schema_ranges
    validate_ranges(ranges)
    pins = {}
    for name, artifact in catalog_artifacts.items():
        override = overrides.get(name, {})
        require(isinstance(override, dict) and set(override).issubset({'kind', 'version', 'release', 'uri'}), 'invalid artifact override fields')
        require(native_baseline is None or 'release' not in override, 'Archive locations derive from the signed baseline')
        old = {} if native_baseline is None else native_baseline['artifacts'].get(name, {})
        if old and all(old.get(field) == value for field, value in
                       (('sha256', artifact['sha256']), ('bytes', artifact['bytes']), ('source_commit', artifact['sourceCommit']))):
            # An unchanged artifact keeps its exact signed pin, including its
            # original release location (whose filename may predate the
            # catalog's archive name), version and kind. Content identity is
            # bound by the digest and the baseline signature.
            require(all(old.get(field) == value for field, value in override.items()),
                    'unchanged artifact cannot change its signed version or kind')
            pins[name] = relocated_pin(old, release_origin) if release_origin is not None else copy.deepcopy(old)
            continue
        default_kind = 'application' if name in APPLICATIONS else 'dependency' if name in DEPENDENCIES else None
        kind = override.get('kind', default_kind)
        require(kind in {'application', 'dependency'}, 'artifact kind must be explicit for unknown components')
        version = override.get('version', 'sha256-' + artifact['sha256'])
        tag = override.get('release', asset_release)
        require(identifier(version) and identifier(tag), 'invalid artifact version or release')
        if artifacts is not None:
            path = Path(artifacts) / artifact['archive']
            require(not path.is_symlink() and path.is_file() and stat.S_ISREG(path.stat().st_mode), 'artifact must be a regular file')
            require(path.stat().st_size == artifact['bytes'] and digest(path) == artifact['sha256'], 'native archive checksum or length differs from catalog')
        uri = override.get('uri')
        if uri is not None:
            require(platform in {'linux-x86_64', 'darwin-arm64'} and scope == 'local'
                    and uri == ('https://dl.tryhamster.dev/releases/components/' + name
                                + '/local-' + platform + '/' + artifact['sourceCommit'] + '/'
                                + artifact['sha256'] + '/' + artifact['archive']),
                    'direct component URI must bind the exact native archive')
        else:
            uri = prefix + (release_id if native_baseline is not None else tag) + '/' + artifact['archive']
        pins[name] = {'kind': kind, 'version': version,
                      'uri': uri,
                      'sha256': artifact['sha256'], 'bytes': artifact['bytes'],
                      'source_commit': artifact['sourceCommit']}
    owner = catalog.get('applications', {}).get('manifest', {}).get('applications', {}).get('agent', {}).get(scope, {}).get('sourceRevision')
    require(owner is None or isinstance(owner, str) and 0 < len(owner) <= 256 and not any(ord(c) < 32 for c in owner), 'invalid authored owner identity')
    encoded = encode(catalog)
    result = {'schema_version': 1, 'generation': generation, 'release_id': release_id,
            'system_version': system_version, 'platform': platform,
            'catalog': {'uri': prefix + release_id + f'/system-native-{scope}-{platform}.json',
                        'sha256': hashlib.sha256(encoded).hexdigest(), 'bytes': len(encoded)},
            'artifacts': pins, 'compatibility': {'host_protocol_min': 1, 'host_protocol_max': 1,
                'backward_compatible': backward_compatible, 'store_schema_ranges': ranges,
                'authored_owner_revision': owner}}
    if native_baseline is not None and platform == 'linux-x86_64':
        result['image'] = dict(native_baseline['image'])
    return result


def signed_envelope(payload, signature, public_key, key_id):
    require(identifier(key_id), 'invalid signing key identity')
    signature, public_key = Path(signature), Path(public_key)
    require(signature.is_file() and not signature.is_symlink() and 8 <= signature.stat().st_size <= 80, 'invalid DER signature file')
    require(public_key.is_file() and not public_key.is_symlink() and public_key.stat().st_size <= 16384, 'invalid public key file')
    key_check = subprocess.run(['openssl', 'pkey', '-pubin', '-in', str(public_key), '-text', '-noout'], capture_output=True, check=False)
    require(key_check.returncode == 0 and b'ASN1 OID: prime256v1' in key_check.stdout, 'signature requires a P256 public key')
    with tempfile.TemporaryDirectory(prefix='system-release-verify-') as temp:
        path = Path(temp) / 'payload.json'
        path.write_bytes(encode(payload))
        result = subprocess.run(['openssl', 'dgst', '-sha256', '-verify', str(public_key.resolve()), '-signature', str(signature.resolve()), str(path)], capture_output=True, check=False)
        require(result.returncode == 0, 'signature does not verify the exact release payload')
    return {'schema_version': 1, 'key_id': key_id, 'payload': base64.b64encode(encode(payload)).decode(), 'signature': base64.b64encode(signature.read_bytes()).decode()}


def write_release(output, catalog, payload, *, scope, signature=None, public_key=None, key_id='system-release', platform='darwin-arm64'):
    require(scope in {'local', 'standalone'}, 'invalid native installation scope')
    require((signature is None) == (public_key is None), 'signature and public key must be supplied together')
    require(platform in PLATFORMS and payload.get('platform') == platform, 'payload platform differs from output platform')
    validate_catalog(catalog, platform)
    prefix = f'system-update-{scope}-{platform}'
    outputs = {f'system-native-{scope}-{platform}.json': encode(catalog), prefix + '.payload.json': encode(payload)}
    require(payload['catalog']['sha256'] == hashlib.sha256(encode(catalog)).hexdigest() and payload['catalog']['bytes'] == len(encode(catalog)), 'payload catalog binding mismatch')
    if signature is not None:
        outputs[prefix + '.json'] = encode(signed_envelope(payload, signature, public_key, key_id))
    root = Path(output)
    require(not root.is_symlink(), 'output directory cannot be a symlink')
    # Check all conflicts before creating or changing any output.
    for name, data in outputs.items():
        path = root / name
        if path.exists() or path.is_symlink():
            require(path.is_file() and not path.is_symlink() and path.read_bytes() == data, 'existing output differs; immutable release not overwritten')
    root.mkdir(parents=True, exist_ok=True)
    for name, data in outputs.items():
        path = root / name
        if path.exists():
            continue
        with tempfile.NamedTemporaryFile(prefix='.release-', dir=root, delete=False) as file:
            temporary = Path(file.name)
            try:
                file.write(data)
                file.flush()
                os.fsync(file.fileno())
                # link is exclusive: a concurrent publisher cannot be overwritten.
                os.link(temporary, path)
            finally:
                temporary.unlink(missing_ok=True)
    return list(outputs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--catalog', type=Path, required=True)
    parser.add_argument('--scope', choices=['local', 'standalone'], default='local')
    parser.add_argument('--platform', choices=tuple(PLATFORMS), default='darwin-arm64')
    parser.add_argument('--release-id', required=True)
    parser.add_argument('--generation', type=int, required=True)
    parser.add_argument('--system-version', required=True)
    parser.add_argument('--asset-release')
    parser.add_argument('--release-origin', default=os.environ.get('SYSTEM_RELEASE_ORIGIN'),
                        help='Authoritative public HTTPS origin; historical pins must be copied and verified before publishing')
    parser.add_argument('--artifacts', type=Path)
    parser.add_argument('--artifact-overrides', type=Path)
    parser.add_argument('--schema-ranges', type=Path)
    parser.add_argument('--backward-compatible', action='store_true')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--signature', type=Path)
    parser.add_argument('--public-key', type=Path)
    parser.add_argument('--native-baseline', type=Path, help='Existing signed target; required for Linux (qualified VM image), optional for Mac')
    parser.add_argument('--native-tools-dir', type=Path, help='Clean owning SRE scripts directory')
    parser.add_argument('--key-id', default='system-release')
    args = parser.parse_args()
    try:
        catalog = load(args.catalog)
        baseline = None
        validate_native = None
        if args.platform == 'linux-x86_64':
            baseline, validate_native = verified_native_baseline(args.native_baseline, args.public_key, args.native_tools_dir)
        else:
            require(args.native_tools_dir is None, 'native tools are used only for Linux metadata')
            if args.native_baseline is not None:
                baseline = verified_darwin_baseline(args.native_baseline, args.public_key)
        payload = build_payload(catalog, scope=args.scope, release_id=args.release_id,
            generation=args.generation, system_version=args.system_version,
            asset_release=args.asset_release, artifacts=args.artifacts,
            artifact_overrides=load(args.artifact_overrides) if args.artifact_overrides else None,
            schema_ranges=load(args.schema_ranges) if args.schema_ranges else None,
            backward_compatible=args.backward_compatible, platform=args.platform, native_baseline=baseline,
            release_origin=args.release_origin)
        if validate_native is not None:
            validate_native(payload)
        files = write_release(args.output, catalog, payload, scope=args.scope,
            signature=args.signature, public_key=args.public_key if args.signature is not None or baseline is None else None,
            key_id=args.key_id, platform=args.platform)
        print(json.dumps({'files': files, 'signed': args.signature is not None,
            'archive_bytes_checked': args.artifacts is not None,
            'runtime_qualified': False, 'published': False}))
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.SubprocessError) as error:
        parser.exit(1, f'portable native release: {error}\n')


if __name__ == '__main__':
    main()
