#!/usr/bin/env python3
"""Trusted-main orchestration for signed release events and track promotion.

All source changes are proposed through pull requests. The SRE publisher owns
signature verification, durable qualification, fencing, and publication.
"""
import argparse
import base64
import hashlib
import importlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import release_production_tests
import release_baseline_repair

from release_track_source import production_prefix
from track_catalog import load as load_catalog, template as catalog_template, is_standalone_target


def source_manifest():
    return load_catalog('distribution/tracks.json')


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def api(repository, path):
    return json.loads(run('gh', 'api', f'repos/{repository}/{path}'))


def paged_items(repository, path, key):
    pages = json.loads(run('gh', 'api', '--paginate', '--slurp', f'repos/{repository}/{path}'))
    return [item for page in pages for item in page[key]]


def integration_ready(repository, sha, event, number=None, base=None):
    """Accept completed canonical integration, never just similarly named checks."""
    runs = api(repository, f'actions/workflows/check.yml/runs?head_sha={sha}&event={event}&per_page=100')['workflow_runs']
    matching = [entry for entry in runs
                if entry['head_sha'] == sha and entry['event'] == event
                and entry['path'] == '.github/workflows/check.yml'
                and entry['head_repository']['full_name'] == repository
                and (entry['head_branch'] == 'main' if number is None else any(
                    pr['number'] == number and pr['head']['sha'] == sha and pr['base']['sha'] == base
                    for pr in entry['pull_requests']))]
    if not matching:
        return False
    latest = max(matching, key=lambda entry: entry['id'])
    if latest['status'] != 'completed' or latest['conclusion'] != 'success':
        return False
    jobs = paged_items(repository,
        f"actions/runs/{latest['id']}/attempts/{latest['run_attempt']}/jobs?per_page=100", 'jobs')
    required = {'system', 'studio', 'agent'}
    if not required.issubset({job['name'] for job in jobs
                             if job['status'] == 'completed' and job['conclusion'] == 'success'}):
        return False
    checks = paged_items(repository, f'commits/{sha}/check-runs?filter=latest&per_page=100', 'check_runs')
    if not checks or any(check['status'] != 'completed' or check['conclusion'] not in
                         ('success', 'neutral', 'skipped') for check in checks):
        return False
    statuses = api(repository, f'commits/{sha}/status')
    return statuses['total_count'] == 0 or statuses['state'] == 'success'


def advance_proposal(repository, number, branch, expected, *, point=False):
    """Revisit the same durable PR; never enable unguarded repository auto-merge."""
    pr = api(repository, f'pulls/{number}')
    result = {'status': 'held', 'url': pr['html_url'], 'state': pr['state']}
    if pr['state'] != 'open':
        return dict(result, status='proposed')
    if (pr['head']['ref'] != branch or pr['head']['repo']['full_name'] != repository
            or pr['base']['ref'] != 'main' or pr['base']['repo']['full_name'] != repository):
        return dict(result, reason='Proposal ownership or base changed')
    files = json.loads(run('gh', 'api', '--paginate', '--slurp', f'repos/{repository}/pulls/{number}/files?per_page=100'))
    if [item['filename'] for page in files for item in page] != ['distribution/tracks.json']:
        return dict(result, reason='Proposal changes more than the track manifest')
    head = pr['head']['sha']
    content = api(repository, f'contents/distribution/tracks.json?ref={head}')
    if (content['encoding'] != 'base64'
            or json.loads(base64.b64decode(content['content'])) != expected):
        return dict(result, reason='Proposal manifest differs from the qualified proposal')
    base = api(repository, 'git/ref/heads/main')['object']['sha']
    comparison = api(repository, f'compare/{base}...{head}')
    if comparison['status'] not in ('ahead', 'identical'):
        # GitHub merges main into this owned branch with an expected-head guard.
        # Its new commit must finish integration before a subsequent cycle merges.
        try:
            run('gh', 'api', '--method', 'PUT', f'repos/{repository}/pulls/{number}/update-branch',
                '-f', f'expected_head_sha={head}')
        except subprocess.CalledProcessError:
            return dict(result, reason='Proposal base update requires resolution')
        return dict(result, reason='Updated proposal base; awaiting exact-head integration')
    if not point and not integration_ready(repository, head, 'pull_request', number, base):
        return dict(result, reason='Exact proposal integration is missing, pending, or unsuccessful')
    observed = api(repository, f'pulls/{number}')
    if (observed['state'] != 'open' or observed['head']['sha'] != head
            or api(repository, 'git/ref/heads/main')['object']['sha'] != base):
        return dict(result, reason='Proposal head or main changed during verification')
    try:
        run('gh', 'pr', 'merge', '--repo', repository, '--squash', '--match-head-commit', head, str(number))
    except subprocess.CalledProcessError:
        if not point:
            raise
        return dict(result, reason='GitHub has not accepted the point proposal')
    return dict(result, status='merged', state='merged', head=head)


def pending_component(root, tools):
    """Consume the durable publisher outbox without granting it source writes."""
    import operator_config
    project = operator_config.project()
    prefix = operator_config.release_prefix()
    uri = prefix + '/channels/component-events.json'
    # Exact object reads work with the release principal's narrow object grant.
    # `gcloud storage cat` may enumerate a missing URL and require bucket listing.
    sys.path.insert(0, str(tools))
    release = importlib.import_module('native_release')
    def storage_command(arguments, **kwargs):
        if arguments[0] == 'gcloud':
            arguments = [arguments[0], '--project=' + operator_config.project(), *arguments[1:]]
        return release.run(arguments, **kwargs)
    storage = release.Storage(storage_command)
    stored = storage.get(uri)
    if stored is None:
        return None
    index = json.loads(stored[0])
    if type(index.get('schema_version')) is not int or index['schema_version'] != 1 or not isinstance(index.get('components'), dict) or len(index['components']) > 128:
        raise ValueError('invalid component publication outbox')
    for offset, (component, artifact) in enumerate(sorted(index['components'].items())):
        if (set(artifact) != {'uri', 'sha256', 'bytes'} or type(artifact['bytes']) is not int
                or not 0 < artifact['bytes'] <= 2 * 1024**2
                or artifact['uri'] != prefix + '/releases/component-events/' + artifact['sha256'] + '.json'
                or len(artifact['sha256']) != 64 or any(c not in '0123456789abcdef' for c in artifact['sha256'])):
            raise ValueError('invalid immutable component event reference')
        event = root / f'event-{offset}.json'
        stored_event = storage.get(artifact['uri'])
        if stored_event is None:
            raise ValueError('component event is unavailable')
        raw = stored_event[0]
        event.write_bytes(raw)
        if len(raw) != artifact['bytes'] or hashlib.sha256(raw).hexdigest() != artifact['sha256']:
            raise ValueError('component event bytes do not match the outbox')
        proposed = root / f'proposal-{offset}.json'
        process = subprocess.run(['python3', 'scripts/update-release-tracks.py', '--event', str(event),
                                  '--tools-dir', str(tools), '--output', str(proposed)], capture_output=True, text=True)
        if process.returncode:
            # Keep failed inputs durable in the producer outbox; another component
            # can still advance. Never echo the signed payload or private context.
            print(json.dumps({'component': component, 'event_digest': artifact['sha256'], 'status': 'held',
                              'reason': 'signature or component update contract failed'}), flush=True)
            continue
        if load_catalog(proposed) != load_catalog('distribution/tracks.json'):
            return proposed
    return None


def propose(path, repository, *, advance=True):
    source = Path('distribution/tracks.json')
    candidate = catalog_template(load_catalog(path))
    current = json.loads(source.read_bytes())
    if candidate == current:
        return {'status': 'current'}
    fingerprint = hashlib.sha256(json.dumps(candidate, sort_keys=True, separators=(',', ':')).encode()).hexdigest()
    branch = 'codex/release-track-' + fingerprint[:24]
    # The PR is the durable polling record across scheduled runs and restarts.
    existing = json.loads(run('gh', 'pr', 'list', '--repo', repository, '--head', branch,
                              '--state', 'all', '--json', 'number,url,state', '--limit', '1'))
    if existing:
        if not advance:
            return {'status': 'proposed', 'url': existing[0]['url']}
        spec = importlib.util.spec_from_file_location('public_point', Path(__file__).with_name('mirror-public-releases.py'))
        mirror = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mirror)
        options = {'point': True} if mirror.direct_preview_point(current, candidate) else {}
        return advance_proposal(repository, existing[0]['number'], branch, candidate, **options)
    run('git', 'switch', '-c', branch)
    source.write_text(json.dumps(candidate, indent=2, ensure_ascii=False) + '\n')
    run('git', 'add', '--', str(source))
    run('git', '-c', 'user.name=System releases', '-c', 'user.email=system-releases@users.noreply.github.com',
        'commit', '-m', 'chore: update qualified release tracks')
    run('git', 'push', '-u', 'origin', branch)
    url = run('gh', 'pr', 'create', '--repo', repository, '--head', branch, '--base', 'main',
              '--title', 'Update qualified System release tracks', '--body',
              'Updates the canonical track manifest from an authenticated component publication or a qualified promotion. Developer preview target validation runs after publication.')
    return {'status': 'proposed', 'url': url}


def preflight(envelope, key, tools, directory):
    """Verify the signed source and exact private targets without publication."""
    sys.path.insert(0, str(tools))
    rollout = importlib.import_module('track_rollout')
    manifest = rollout.verify(envelope.read_bytes(), key)
    if manifest != load_catalog('distribution/tracks.json'):
        raise ValueError('Signed preflight manifest differs from accepted source')
    spec = importlib.util.spec_from_file_location('system_track_proposal', Path(__file__).with_name('update-release-tracks.py'))
    proposal = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(proposal)
    targets = 0
    for name, entry in manifest['tracks'].items():
        destination = directory / name
        destination.mkdir()
        proposal.verify_targets({'tracks': {'developer-preview': entry}}, {'targets': entry['targets']},
                                rollout.tracks, rollout.release, key, destination)
        targets += len(entry['targets'])
    return {'status': 'verified', 'tracks': len(manifest['tracks']), 'targets': targets,
            'published': False, 'source_changes': False}


def smoke_candidate(payload, result, key, tools, directory, commit, repository):
    """Verify frozen metadata and the real configuration consumer, then attest."""
    sys.path.insert(0, str(tools))
    rollout = importlib.import_module('track_rollout')
    import operator_config
    def storage_run(args, **options):
        if args and args[0] == 'gcloud':
            args = [args[0], '--project=' + operator_config.project(), *args[1:]]
        return rollout.release.run(args, **options)
    storage = rollout.release.Storage(storage_run)
    digest, destination = result['digest'], result['destination']
    frozen = storage.get(rollout.snapshot_uri(digest))
    if frozen is None:
        raise ValueError('Frozen smoke input is unavailable')
    manifest = rollout.verify(frozen[0], key)
    entry = manifest['tracks'][destination]
    if (rollout.tracks.digest(entry) != digest
            or json.loads(payload.read_bytes()) != manifest):
        raise ValueError('Smoke input differs from the frozen signed destination')
    if storage.get(rollout.track_smoke.uri(digest)):
        rollout.track_smoke.read(storage, digest, destination, entry, entry, key, time.time())
        return
    run_id = os.environ.get('GITHUB_RUN_ID', '')
    if (not re.fullmatch(r'[1-9][0-9]*', run_id)
            or os.environ.get('GITHUB_REF') != 'refs/heads/main'
            or os.environ.get('GITHUB_WORKFLOW_REF') != repository + '/.github/workflows/release-tracks.yml@refs/heads/main'):
        raise ValueError('Only the protected main release workflow can attest smokes')
    workflow = api(repository, 'actions/runs/' + run_id)
    if (workflow['head_sha'] != commit or workflow['head_branch'] != 'main'
            or workflow['path'] != '.github/workflows/release-tracks.yml'
            or workflow['head_repository']['full_name'] != repository):
        raise ValueError('Smoke workflow provenance differs from accepted main')
    spec = importlib.util.spec_from_file_location('system_smoke_targets', Path(__file__).with_name('update-release-tracks.py'))
    verifier = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(verifier)
    target_dir = directory / ('smoke-targets-' + digest)
    target_dir.mkdir()
    verifier.verify_targets({'tracks': {'developer-preview': entry}}, {'targets': entry['targets']},
                            rollout.tracks, rollout.release, key, target_dir, metadata_store=storage)
    studio = entry['components']['studio']
    studio_commit = studio.get('target_revisions', {}).get('kubernetes-linux-x86_64', studio)['source_commit']
    # The ignored test is only a harness. Its production evaluator and wire
    # types must be exactly those in the selected Studio component.
    for file in ('features.rs', 'wire.rs'):
        source = 'apps/studio/server/src/system_updates/' + file
        try:
            selected = run('git', 'show', studio_commit + ':' + source)
        except subprocess.CalledProcessError:
            run('git', 'fetch', '--no-tags', 'origin', studio_commit)
            selected = run('git', 'show', studio_commit + ':' + source)
        current = Path(source).read_text()
        if production_prefix(selected) != production_prefix(current):
            raise ValueError('Selected Studio feature evaluator differs from the workflow harness')
    targets = rollout.track_smoke.required_targets(entry)
    for target in sorted(targets):
        resolved = json.loads(run('cargo', 'run', '--locked', '-q', '-p', 'system-setup', '--bin', 'system',
                                  '--', 'tracks', 'resolve', str(payload), destination, target))
        if resolved['manifest_digest'] != digest or resolved['release'] != entry:
            raise ValueError('System consumer resolved a different configuration')
    env = dict(os.environ, SYSTEM_RELEASE_SMOKE_PAYLOAD=str(payload.resolve()),
               SYSTEM_RELEASE_SMOKE_TRACK=destination, SYSTEM_RELEASE_SMOKE_EXPECTED_DIGEST=digest)
    output = subprocess.check_output([
        'cargo', 'test', '--locked', '--manifest-path', 'apps/studio/server/Cargo.toml',
        '-p', 'studio', '--lib', 'system_updates::features::tests::release_smoke_fixture',
        '--', '--ignored', '--exact'], env=env, text=True)
    if not re.search(r'test result: ok\. 1 passed;', output):
        raise ValueError('Exact Studio configuration smoke did not execute once')
    checks = sorted(rollout.track_smoke.CHECKS | {'feature-defaults'})
    receipt = dict(schema_version=1, entry_digest=digest, track=destination, source_commit=commit,
                   studio_source_commit=studio_commit,
                   workflow_run_id=int(run_id), checked_at=int(time.time()),
                   targets={target: dict(status='passed', checks=checks) for target in targets})
    receipt_file, signed = directory / (digest + '-smoke.json'), directory / (digest + '-smoke.signed.json')
    receipt_file.write_bytes(rollout.tracks.encoded(receipt))
    rollout.release.sign(receipt_file, key, signed, validator=rollout.track_smoke.validate)
    storage.immutable(signed, rollout.track_smoke.uri(digest))


def stage_tenant_baseline(result, accepted, key, tools, directory, commit, repository, rollout, storage):
    """Initialize fresh preview tenants with reviewed binaries and General defaults."""
    record = result.get('candidate') or {}
    if (result.get('stage') != 'developer-preview' or record.get('baseline_repair')
            or (record.get('production_test') or {}).get('stages')):
        return result
    payload = directory / 'tenant-baseline.json'
    envelope = directory / 'tenant-baseline.signed.json'
    publisher = tools / 'publish-tracks.py'
    selection = ('--source', 'developer-preview', '--destination', 'general-release', '--tenant-only')
    run('python3', str(publisher), 'prepare', '--payload', str(accepted),
        '--output', str(payload), *selection)
    run('python3', str(publisher), 'sign-candidate', '--payload', str(payload),
        '--envelope', str(envelope), '--public-key', str(key), '--repository', '.',
        '--commit', commit, *selection)
    manifest = rollout.verify(envelope.read_bytes(), key)
    digest = rollout.tracks.digest(manifest['tracks']['general-release'])
    rollout.snapshot(storage, digest, envelope.read_bytes(), key, 'general-release')
    smoke_candidate(payload, {'digest': digest, 'destination': 'general-release'},
                    key, tools, directory, commit, repository)
    staged = release_production_tests.retry_mutation(
        rollout, rollout.stage_baseline_repair, result['digest'], envelope, key, storage, tenant_only=True)
    return dict(result, candidate=staged)


def mirror_manifest_digest(payload):
    """Canonical sha256 of a verified track manifest.

    Matches the release tooling manifest digest: sorted compact JSON of the
    verified payload, not the signed envelope. Envelope signatures change
    across retries of the same manifest.
    """
    encoded = json.dumps(payload, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode()
    return hashlib.sha256(encoded).hexdigest()


def mirror_conflict_tag(commit, payload):
    """Immutable tag for an accepted manifest that differs from ``tracks-<commit>``."""
    return 'tracks-' + commit + '-' + mirror_manifest_digest(payload)[:12]


def publish_private_mirror(path, commit, repository, tools, key):
    """Mirror verified bytes privately without changing the binary Latest release.

    A retry reuses ``tracks-<commit>`` when that release is byte-identical or
    digest-equal to the accepted manifest. A different manifest stays where it
    is. This publication records the accepted manifest under its digest tag
    instead, and a later retry of that same manifest reuses the digest tag.
    Creating either release does not promote a track.
    """
    if run('gh', 'api', f'repos/{repository}', '--jq', '.private') != 'true':
        raise RuntimeError('Private release mirror requires a private repository')
    sys.path.insert(0, str(tools))
    rollout = importlib.import_module('track_rollout')
    expected = path.read_bytes()
    expected_payload = rollout.verify(expected, key)
    digest = mirror_manifest_digest(expected_payload)
    # The commit tag remains the stable name. The digest tag is only used when
    # that immutable release already holds a different verified manifest.
    tags = ('tracks-' + commit, mirror_conflict_tag(commit, expected_payload))

    def lookup(tag):
        result = subprocess.run(['gh', 'api', f'repos/{repository}/releases/tags/{tag}'],
                                capture_output=True, text=True)
        if result.returncode:
            if '(HTTP 404)' in result.stderr:
                return None
            raise RuntimeError('Cannot inspect the private release mirror')
        metadata = json.loads(result.stdout)
        assets = [asset for asset in metadata.get('assets', []) if asset.get('name') == 'tracks.json']
        if metadata.get('draft') is not False or len(assets) != 1 or not 0 < assets[0]['size'] <= 2 * 1024**2:
            raise RuntimeError('Private release mirror has invalid metadata')
        return metadata

    def matches(tag):
        with tempfile.TemporaryDirectory(prefix='system-tracks-readback-') as temporary:
            run('gh', 'release', 'download', tag, '--repo', repository, '--pattern', 'tracks.json', '--dir', temporary)
            downloaded = Path(temporary) / 'tracks.json'
            if not 0 < downloaded.stat().st_size <= 2 * 1024**2:
                raise RuntimeError('Private release mirror exceeds the metadata bound')
            observed = downloaded.read_bytes()
            observed_payload = rollout.verify(observed, key)
            return observed == expected or mirror_manifest_digest(observed_payload) == digest

    def create(tag):
        # gh's # suffix changes the display label, not the immutable asset name.
        with tempfile.TemporaryDirectory(prefix='system-tracks-upload-') as temporary:
            asset = Path(temporary) / 'tracks.json'
            asset.write_bytes(expected)
            run('gh', 'release', 'create', tag, '--repo', repository, '--target', commit,
                '--latest=false', '--title', 'System release tracks ' + commit[:12],
                '--notes', 'Signed release-track manifest for the exact linked source commit.', str(asset))

    for tag in tags:
        if lookup(tag) is None:
            create(tag)
            if lookup(tag) is None:
                raise RuntimeError('Private release mirror publication is unconfirmed')
            if not matches(tag):
                raise RuntimeError('Immutable private release conflicts with accepted manifest')
            return tag
        if matches(tag):
            return tag
    raise RuntimeError('Immutable private release conflicts with accepted manifest')


def publish_public_mirror(envelope, key, tools):
    """Mirror the exact qualified envelope after the SRE GCS publication succeeds."""
    run('python3', 'scripts/mirror-public-releases.py', '--envelope', str(envelope),
        '--public-key', str(key), '--install-script', 'distribution/install.sh', '--tools-dir', str(tools))


def public_preview_visible(expected, key):
    """Read the signed public channel through the same origin as an installation."""
    r2 = importlib.import_module('r2_release')
    rollout = importlib.import_module('track_rollout')
    uri = r2.ORIGIN + '/channels/tracks.json'
    current = r2.read_public(uri)
    if not current:
        return False
    data = current[0]
    value = json.loads(data)
    if 'tracks' in value:
        signature = r2.read_public(uri + '.sig', limit=128)
        if not signature:
            return False
        data = json.dumps({'schema_version': 1, 'key_id': 'system-releases-v1',
                           'payload': base64.b64encode(data).decode(),
                           'signature': base64.b64encode(signature[0]).decode()}).encode()
    return rollout.verify(data, key)['tracks']['developer-preview'] == expected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=['component', 'reconcile', 'preflight', 'baseline'])
    parser.add_argument('--event-uri')
    parser.add_argument('--candidate-digest')
    parser.add_argument('--tools-dir', type=Path, required=True)
    parser.add_argument('--observations', type=int, default=1)
    parser.add_argument('--preview-seconds', type=int, default=0)
    parser.add_argument('--early-seconds', type=int, default=0)
    args = parser.parse_args()
    if args.operation == 'baseline' and not re.fullmatch(r'[a-f0-9]{64}', args.candidate_digest or ''):
        raise ValueError('Explicit baseline repair requires the frozen release candidate digest')
    if args.operation == 'baseline' and (os.environ.get('GITHUB_EVENT_NAME') != 'workflow_dispatch'
            or os.environ.get('GITHUB_WORKFLOW_REF') != release_production_tests.PRODUCER
            or os.environ.get('GITHUB_REF') != 'refs/heads/main'):
        raise ValueError('A general baseline repair requires the protected manual workflow')
    if not 1 <= args.observations <= 60:
        raise ValueError('observation count must be between one and sixty')
    if not (0 <= args.preview_seconds <= 86400 and 0 <= args.early_seconds <= 86400):
        raise ValueError('observation durations must be between 0 and 86400 seconds')
    sys.path.insert(0, str(args.tools_dir.resolve()))
    import operator_config
    operator_config.project()
    operator_config.bucket('SYSTEM_ARTIFACT_BUCKET')
    operator_config.bucket('SYSTEM_STATE_BUCKET')
    operator_config.kms_arguments()
    accepted_source = source_manifest()
    if any(is_standalone_target(target)
           for entry in accepted_source['tracks'].values() for target in entry['targets']):
        import standalone_release
        standalone_release.native.validate_deployment()
    repository = os.environ.get('GITHUB_REPOSITORY', 'gethamster/oss-system')
    if repository != 'gethamster/oss-system':
        raise ValueError('release automation must run in the owning System repository')
    commit = run('git', 'rev-parse', 'HEAD')
    key = Path('distribution/native/release-public-key.pem').resolve()
    tools = args.tools_dir.resolve()
    publisher = tools / 'publish-tracks.py'
    with tempfile.TemporaryDirectory(prefix='system-track-automation-') as temporary:
        root = Path(temporary)
        accepted = root / 'accepted.json'
        accepted.write_text(json.dumps(accepted_source, sort_keys=True, separators=(',', ':')))
        proposal = root / 'proposed.json'
        result = {'status': 'qualifying'}
        if args.operation == 'component':
            if not args.event_uri:
                raise ValueError('signed component event URI is required')
            run('python3', 'scripts/update-release-tracks.py', '--event-uri', args.event_uri,
                '--tools-dir', str(tools), '--output', str(proposal))
            print(json.dumps(propose(proposal, repository, advance=False)))
            return
        else:
            envelope = root / 'tracks.json'
            if args.operation == 'preflight':
                run('python3', str(publisher), 'sign', '--payload', str(accepted),
                    '--envelope', str(envelope), '--public-key', str(key), '--repository', '.', '--commit', commit)
                print(json.dumps(preflight(envelope, key, tools, root)))
                return
            # The protected workflow already runs release-tool checks. The signer
            # verifies accepted ancestry and an unchanged canonical catalog;
            # unrelated application CI or main commits do not restart a release.
            run('python3', str(publisher), 'sign', '--payload', str(accepted),
                '--envelope', str(envelope), '--public-key', str(key), '--repository', '.', '--commit', commit)
            if args.operation == 'baseline':
                if os.environ.get('GITHUB_EVENT_NAME') != 'workflow_dispatch':
                    raise ValueError('A general baseline repair requires an explicit workflow dispatch')
                rollout = importlib.import_module('track_rollout')
                storage = rollout.release.Storage(lambda arguments, **options: rollout.release.run(
                    [arguments[0], '--project=' + operator_config.project(), *arguments[1:]]
                    if arguments[0] == 'gcloud' else arguments, **options))
                record = release_production_tests.retry_mutation(
                    rollout, rollout.stage_baseline_repair, args.candidate_digest, envelope, key, storage)
                repair = record['baseline_repair']
                if repair['status'] == 'awaiting_smoke':
                    smoke_candidate(accepted, {'digest': repair['entry_digest'], 'destination': 'general-release'},
                                    key, tools, root, commit, repository)
                    record = release_production_tests.retry_mutation(
                        rollout, rollout.stage_baseline_repair, args.candidate_digest, envelope, key, storage)
                record = release_baseline_repair.execute(record, envelope, rollout, storage, key, root, tools)
                print(json.dumps({'status': record['status'] if record['status'] == 'failed_cleaned' else record['baseline_repair']['status'], 'digest': record['digest'],
                                  'baseline_digest': record['baseline_repair']['entry_digest']}))
                return
            published = False
            public_published = False
            attempt, smokes = 0, 0
            while attempt < args.observations:
                output = run('python3', str(publisher), 'cycle', '--repository', '.', '--commit', commit,
                             '--public-key', str(key),
                             '--envelope', str(envelope), '--output', str(proposal),
                             '--preview-seconds', str(args.preview_seconds),
                             '--early-seconds', str(args.early_seconds))
                print(output, flush=True)
                result = json.loads(output)
                published = result.get('published') is True
                if published and not public_published:
                    if operator_config.release_prefix() != 'https://dl.tryhamster.dev':
                        publish_public_mirror(envelope, key, tools)
                    if not public_preview_visible(accepted_source['tracks']['developer-preview'], key):
                        print(json.dumps({'status': 'waiting-for-public-preview', 'published': True}))
                        return
                    public_published = True
                    pending = pending_component(root, tools)
                    if pending:
                        print(json.dumps(propose(pending, repository)))
                        return
                if result.get('status') == 'smoke-required':
                    smoke_candidate(proposal, result, key, tools, root, commit, repository)
                    proposal.unlink()
                    smokes += 1
                    if smokes > 3:
                        raise ValueError('Smoke cycle did not advance')
                    continue
                if result.get('status') in ('release-test-required', 'early-qualified', 'cleanup-required'):
                    rollout = importlib.import_module('track_rollout')
                    storage = rollout.release.Storage(lambda arguments, **options: rollout.release.run(
                        [arguments[0], '--project=' + operator_config.project(), *arguments[1:]]
                        if arguments[0] == 'gcloud' else arguments, **options))
                    if result['status'] == 'release-test-required':
                        result = stage_tenant_baseline(result, accepted, key, tools, root, commit,
                                                       repository, rollout, storage)
                    candidate = release_production_tests.next_step(result, rollout, storage, key, root)
                    print(json.dumps({'status': candidate['status'], 'digest': candidate['digest']}), flush=True)
                    if candidate['status'] in ('release_complete', 'failed_cleaned'):
                        result = {'status': candidate['status'], 'digest': candidate['digest'], 'published': published}
                        break
                    attempt += 1
                    continue
                attempt += 1
                busy = (result.get('status') == 'held' and result.get('reason') == 'mutation_busy'
                        and result.get('retryable') is True)
                if proposal.exists() or result.get('status') == 'current' or result.get('status') == 'held' and not busy:
                    break
                if attempt < args.observations:
                    time.sleep(5 if busy else 60)
        result = propose(proposal, repository) if proposal.exists() else result
        if args.operation == 'reconcile':
            # The qualified SRE cycle already publishes and reads back the signed
            # private GCS channel. Repository visibility is unrelated to promotion.
            result['published'] = published
            if published:
                result['publication_uri'] = operator_config.release_prefix() + '/channels/tracks.json'
                result['private_mirror'] = publish_private_mirror(envelope, commit, repository, tools, key)
                result['public_mirror'] = 'https://dl.tryhamster.dev'
        print(json.dumps(result))


if __name__ == '__main__':
    main()
