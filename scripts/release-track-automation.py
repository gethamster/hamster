#!/usr/bin/env python3
"""Trusted-main orchestration for signed release events and track promotion.

All source changes are proposed through pull requests. The SRE publisher owns
signature verification, durable qualification, fencing, and publication.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def pending_component(root, tools):
    """Consume the durable publisher outbox without granting it source writes."""
    uri = 'gs://oss-foundry-system-artifacts/channels/component-events.json'
    result = subprocess.run(['gcloud', 'storage', 'cat', uri, '--project', 'oss-foundry'], capture_output=True)
    if result.returncode:
        if b'No URLs matched' in result.stderr or b'NOT_FOUND' in result.stderr or b'not found: 404' in result.stderr:
            return None
        raise RuntimeError('Cannot read the authenticated component publication outbox')
    if len(result.stdout) > 2 * 1024**2:
        raise ValueError('component publication outbox exceeds its limit')
    index = json.loads(result.stdout)
    if type(index.get('schema_version')) is not int or index['schema_version'] != 1 or not isinstance(index.get('components'), dict) or len(index['components']) > 128:
        raise ValueError('invalid component publication outbox')
    for offset, (component, artifact) in enumerate(sorted(index['components'].items())):
        if (set(artifact) != {'uri', 'sha256', 'bytes'} or type(artifact['bytes']) is not int
                or not 0 < artifact['bytes'] <= 2 * 1024**2
                or artifact['uri'] != 'gs://oss-foundry-system-artifacts/releases/component-events/' + artifact['sha256'] + '.json'
                or len(artifact['sha256']) != 64 or any(c not in '0123456789abcdef' for c in artifact['sha256'])):
            raise ValueError('invalid immutable component event reference')
        event = root / f'event-{offset}.json'
        metadata = json.loads(run('gcloud', 'storage', 'objects', 'describe', artifact['uri'], '--project', 'oss-foundry', '--format=json(size,generation)'))
        if int(metadata['size']) != artifact['bytes'] or not str(metadata['generation']).isdigit():
            raise ValueError('component event storage identity differs from the outbox')
        run('gcloud', 'storage', 'cp', artifact['uri'] + '#' + str(metadata['generation']), str(event), '--project', 'oss-foundry')
        raw = event.read_bytes()
        if len(raw) != artifact['bytes'] or hashlib.sha256(raw).hexdigest() != artifact['sha256']:
            raise ValueError('component event bytes do not match the outbox')
        proposed = root / f'proposal-{offset}.json'
        process = subprocess.run(['python3', 'scripts/update-release-tracks.py', '--event', str(event),
                                  '--tools-dir', str(tools), '--output', str(proposed)], capture_output=True, text=True)
        if process.returncode:
            # Keep failed inputs durable in the producer outbox; another component
            # can still advance. Never echo the signed payload or private context.
            print(json.dumps({'component': component, 'event_digest': artifact['sha256'], 'status': 'held',
                              'reason': 'signature, expected component pin, or target validation failed'}), flush=True)
            continue
        if json.loads(proposed.read_bytes()) != json.loads(Path('distribution/tracks.json').read_bytes()):
            return proposed
    return None


def propose(path, repository):
    source = Path('distribution/tracks.json')
    if json.loads(path.read_bytes()) == json.loads(source.read_bytes()):
        return {'status': 'current'}
    fingerprint = hashlib.sha256(path.read_bytes()).hexdigest()
    branch = 'codex/release-track-' + fingerprint[:24]
    # A replay reuses the existing proposal instead of rewriting its branch.
    existing = json.loads(run('gh', 'pr', 'list', '--repo', repository, '--head', branch,
                              '--state', 'all', '--json', 'url,state', '--limit', '1'))
    if existing:
        return {'status': 'proposed', 'url': existing[0]['url'], 'state': existing[0]['state']}
    run('git', 'switch', '-c', branch)
    source.write_text(json.dumps(json.loads(path.read_bytes()), indent=2, ensure_ascii=False) + '\n')
    run('git', 'add', '--', str(source))
    run('git', '-c', 'user.name=System releases', '-c', 'user.email=system-releases@users.noreply.github.com',
        'commit', '-m', 'chore: update qualified release tracks')
    run('git', 'push', '-u', 'origin', branch)
    url = run('gh', 'pr', 'create', '--repo', repository, '--head', branch, '--base', 'main',
              '--title', 'Update qualified System release tracks', '--body',
              'Updates the canonical track manifest from an authenticated component publication or an exact qualified promotion. Required integration checks must pass before publication.')
    run('gh', 'pr', 'merge', '--repo', repository, '--auto', '--squash', url)
    return {'status': 'proposed', 'url': url}


def publish_public(path, commit, repository, tools, key):
    if run('gh', 'api', f'repos/{repository}', '--jq', '.private') != 'false':
        raise RuntimeError('Public release publication is held: source repository is still private')
    tag = 'tracks-' + commit
    existing = subprocess.run(['gh', 'release', 'view', tag, '--repo', repository], capture_output=True)
    if existing.returncode == 0:
        with tempfile.TemporaryDirectory(prefix='system-tracks-readback-') as temporary:
            run('gh', 'release', 'download', tag, '--repo', repository, '--pattern', 'tracks.json', '--dir', temporary)
            # ECDSA signatures may differ; compare the verified payload bytes.
            import sys
            sys.path.insert(0, str(tools))
            import track_rollout
            prior = (Path(temporary) / 'tracks.json').read_bytes()
            if track_rollout.verify(prior, key) != track_rollout.verify(path.read_bytes(), key):
                raise RuntimeError('Immutable public release conflicts with accepted manifest')
        return
    run('gh', 'release', 'create', tag, '--repo', repository, '--target', commit,
        '--latest', '--title', 'System release tracks ' + commit[:12],
        '--notes', 'Signed release-track manifest for the exact linked source commit.', str(path) + '#tracks.json')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=['component', 'reconcile'])
    parser.add_argument('--event-uri')
    parser.add_argument('--tools-dir', type=Path, required=True)
    parser.add_argument('--canaries', type=Path)
    parser.add_argument('--observations', type=int, default=1)
    args = parser.parse_args()
    if not 1 <= args.observations <= 60:
        raise ValueError('observation count must be between one and sixty')
    repository = os.environ.get('GITHUB_REPOSITORY', 'gethamster/oss-system')
    if repository != 'gethamster/oss-system':
        raise ValueError('release automation must run in the owning System repository')
    commit = run('git', 'rev-parse', 'HEAD')
    key = Path('distribution/native/release-public-key.pem').resolve()
    tools = args.tools_dir.resolve()
    publisher = tools / 'publish-tracks.py'
    with tempfile.TemporaryDirectory(prefix='system-track-automation-') as temporary:
        root = Path(temporary)
        proposal = root / 'proposed.json'
        if args.operation == 'component':
            if not args.event_uri:
                raise ValueError('signed component event URI is required')
            run('python3', 'scripts/update-release-tracks.py', '--event-uri', args.event_uri,
                '--tools-dir', str(tools), '--output', str(proposal))
        else:
            if not args.canaries:
                raise ValueError('explicitly enrolled canary configuration is required')
            pending = pending_component(root, tools)
            if pending:
                print(json.dumps(propose(pending, repository)))
                return
            envelope = root / 'tracks.json'
            run('python3', str(publisher), 'sign', '--payload', 'distribution/tracks.json',
                '--envelope', str(envelope), '--public-key', str(key), '--repository', '.', '--commit', commit)
            published = False
            for attempt in range(args.observations):
                output = run('python3', str(publisher), 'cycle', '--repository', '.', '--commit', commit,
                             '--public-key', str(key), '--canaries', str(args.canaries),
                             '--envelope', str(envelope), '--output', str(proposal))
                print(output, flush=True)
                published = json.loads(output).get('published') is True
                if proposal.exists():
                    break
                if attempt + 1 < args.observations:
                    time.sleep(60)
            if published:
                publish_public(envelope, commit, repository, tools, key)
        result = propose(proposal, repository) if proposal.exists() else {'status': 'qualifying'}
        print(json.dumps(result))


if __name__ == '__main__':
    main()
