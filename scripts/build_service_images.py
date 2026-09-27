#!/usr/bin/env python3
"""Publish fixed reviewed service sources on the native cluster, separately from deployment."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
REGISTRY = 'us-central1-docker.pkg.dev/horde-fleet/hamster-system'
HORDE_IMAGE = REGISTRY + '/horde@sha256:348d9e8d5333f2943cb2eba995e5e900b0efdba5d23a9fcbe5470e4e2ca72d3c'
PROFILES = {
    'signals': {'name': 'signals', 'image': 'signals', 'tag': '0.1.4',
                'revision': 'a6a852e57fb7ee9ded27e91ffa56432011a839d1',
                'source': 'https://github.com/gethamster/signals', 'dockerfile': 'Dockerfile'},
    'bridge': {'name': 'bridge', 'image': 'horde-bridge',
               'tag': 'git-436e0bd38a84bfc2c6dc45c2480e58bab64a94eb',
               'revision': '436e0bd38a84bfc2c6dc45c2480e58bab64a94eb',
               'source': 'https://github.com/gethamster/system', 'dockerfile': 'bridge/Dockerfile'},
}


def profile(name):
    if name not in PROFILES:
        raise ValueError('unsupported service publication profile')
    return dict(PROFILES[name])


def load_base():
    # A private module instance keeps adaptation isolated from the Adam CLI and
    # from other profiles. Its established lock/stop/cache lifecycle is reused.
    spec = importlib.util.spec_from_file_location('native_builder_base', ROOT / 'scripts/build_adam_images.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def labels(p):
    result = {'org.opencontainers.image.revision': p['revision'],
              'org.opencontainers.image.source': p['source']}
    if p['name'] == 'signals':
        result['org.opencontainers.image.version'] = p['tag']
    else:
        result['org.opencontainers.image.base.name'] = HORDE_IMAGE
    return result


def replace_exact(text, before, after, count):
    if text.count(before) != count:
        raise ValueError('native builder template changed; adaptation needs review')
    return text.replace(before, after)


def build_script(p, cache_only):
    shell = load_base().build_script(cache_only)
    # Fail closed if the existing reviewed template changes. Preserve disk
    # controls, ephemeral login, immutable-tag denial, trap and metadata receipt.
    loops = 1 if cache_only else 2
    shell = replace_exact(shell, 'for target in branch-agent adam-runs; do',
                          'for target in ' + p['image'] + '; do', loops)
    shell = replace_exact(shell, 'ref="$REGISTRY/adam-${target#adam-}:git-$SOURCE_REV"',
                          'ref="$REGISTRY/' + p['image'] + ':' + p['tag'] + '"', loops)
    if not cache_only:
        shell = replace_exact(shell, 'not found|manifest unknown|NAME_UNKNOWN|MANIFEST_UNKNOWN',
                              'manifest unknown|NAME_UNKNOWN|MANIFEST_UNKNOWN|: not found([[:space:]]|$)', 1)
    shell = replace_exact(shell, 'https://github.com/gethamster/adam', p['source'], 1)
    extra = (' --label org.opencontainers.image.version=' + p['tag'] if p['name'] == 'signals'
             else ' --build-arg HORDE_IMAGE=' + HORDE_IMAGE +
                  ' --label org.opencontainers.image.base.name=' + HORDE_IMAGE)
    shell = replace_exact(shell, '--file examples/branch-agent/Dockerfile --target "$target"',
                          '--file ' + p['dockerfile'] + extra, 1)
    shell = replace_exact(shell, "'cacheOnly':os.environ", "'profile':'" + p['name'] + "','cacheOnly':os.environ", 2)
    return shell


def validate_source(repo, p):
    remote = subprocess.check_output(['git', '-C', str(repo), 'remote', 'get-url', 'origin']).decode().strip()
    expected = p['source']
    allowed = {expected, expected + '.git', 'git@github.com:' + expected.split('github.com/')[1] + '.git'}
    if remote not in allowed:
        raise ValueError('source repository origin does not match the approved profile')
    subprocess.run(['git', '-C', str(repo), 'merge-base', '--is-ancestor', p['revision'], 'origin/main'], check=True)


def lifecycle(p):
    base = load_base()
    archive = base.source_archive

    def approved_archive(repo, revision, destination):
        if revision != p['revision']:
            raise ValueError('source revision is not the accepted profile commit')
        validate_source(repo, p)
        return archive(repo, revision, destination)

    base.source_archive = approved_archive
    base.build_script = lambda cache_only: build_script(p, cache_only)
    return base


def existing_tag(p):
    ref = REGISTRY + '/' + p['image'] + ':' + p['tag']
    result = subprocess.run(['docker', 'buildx', 'imagetools', 'inspect', ref,
                             '--format', '{{json .Manifest}}'], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode:
        error = result.stderr.decode(errors='replace')
        if re.search(r'manifest unknown|NAME_UNKNOWN|MANIFEST_UNKNOWN|: not found(?:\s|$)', error):
            return None
        raise RuntimeError('registry tag lookup uncertain; publication held')
    digest = json.loads(result.stdout).get('digest')
    if not isinstance(digest, str) or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
        raise ValueError('registry returned no immutable tag digest')
    return digest


def verify_artifact(p, receipt, inspect):
    if (receipt.get('sourceRevision') != p['revision'] or receipt.get('profile') != p['name']
            or receipt.get('cacheOnly') is not False):
        raise ValueError('receipt does not identify the accepted service publication')
    digest = receipt.get('images', {}).get(p['image'])
    if not isinstance(digest, str) or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
        raise ValueError('receipt lacks an immutable image digest')
    ref = REGISTRY + '/' + p['image'] + '@' + digest
    image = inspect(ref)
    actual = image['Config'].get('Labels', {})
    if ref not in image.get('RepoDigests', []) or any(actual.get(k) != v for k, v in labels(p).items()):
        raise ValueError('artifact digest or source/base labels mismatch; publication held')
    return dict(receipt, artifactIdentityVerified=True,
                verifiedArtifacts={p['image']: {'reference': ref, 'labels': actual}},
                runtimeValidation='required separately before promotion')


def save_receipt(path, receipt):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, 'w') as out:
        json.dump(receipt, out, indent=2)
        out.write('\n')
    os.chmod(path, 0o600)


def run(args):
    p = profile(args.profile)
    if args.reuse_receipt:
        receipt = verify_artifact(p, json.loads(args.reuse_receipt.read_text()), load_base().inspect_existing)
        save_receipt(args.receipt, receipt)
        return
    validate_source(args.repo, p)
    adapter = lifecycle(p)
    args.revision = p['revision']
    if args.render:
        epoch = int(subprocess.check_output(['git', '-C', str(args.repo), 'show', '-s', '--format=%ct', args.revision]))
        # Installation resources already exist. Render only the prospective Job.
        print(json.dumps(adapter.job(args.revision, epoch, args.cache_only), indent=2))
        return
    if not args.cache_only:
        digest = existing_tag(p)
        if digest:
            receipt = {'profile':p['name'], 'sourceRevision':p['revision'], 'cacheOnly':False,
                       'images':{p['image']:digest}, 'existingTagReconciled':True}
            save_receipt(args.receipt, verify_artifact(p, receipt, adapter.inspect_existing))
            return
    adapter.run(args)
    receipt = json.loads(Path(args.receipt).read_text())
    if not args.cache_only:
        # An interrupted write is never retried automatically. Exact immutable
        # registry identities must be reconciled before another invocation.
        receipt = verify_artifact(p, receipt, adapter.inspect_existing)
    save_receipt(args.receipt, receipt)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--profile', required=True, choices=PROFILES)
    parser.add_argument('--repo', required=True, type=Path)
    parser.add_argument('--receipt', required=True)
    parser.add_argument('--cache-only', action='store_true')
    parser.add_argument('--render', action='store_true')
    parser.add_argument('--reuse-receipt', type=Path)
    args = parser.parse_args()
    if args.reuse_receipt and (args.render or args.cache_only):
        parser.error('receipt reuse cannot render or build cache')
    run(args)


if __name__ == '__main__':
    main()
