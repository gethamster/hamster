"""Restore public mirrors at the admitted System and locked Adam identities."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def git(path, *args):
    return subprocess.check_output(['git', '-c', 'credential.helper=', '-c', 'core.hooksPath=/dev/null',
        '-c', 'http.followRedirects=false', '-C', str(path), *args], text=True).strip()


def fetch(root, repository, revision, bare=False):
    root.mkdir()
    git(root, 'init', '--quiet', *(['--bare'] if bare else []))
    git(root, 'remote', 'add', 'origin', 'https://github.com/gethamster/' + repository + '.git')
    git(root, 'fetch', '--quiet', '--depth=1', 'origin', revision)
    git(root, 'update-ref', 'refs/heads/main', revision)
    if not bare:
        git(root, 'checkout', '--quiet', '--detach', revision)
    return git(root, 'rev-parse', revision + '^{tree}')


def prepare(identity, root):
    if (identity.get('repository_id') != 'gethamster/oss-system'
            or not all(re.fullmatch('[a-f0-9]{40}', identity.get(key, '')) for key in ('commit_sha', 'tree_sha'))):
        raise ValueError('The admitted System source identity is required')
    root.mkdir(parents=True, exist_ok=True)
    source = root / 'source'
    if fetch(source, 'oss-system', identity['commit_sha']) != identity['tree_sha']:
        raise ValueError('Public System mirror differs from the admitted source')
    lock = (source / 'apps/agent/Cargo.lock').read_text()
    revisions = set(re.findall(r'source = "git\+https://github\.com/gethamster/adam\.git\?rev=([a-f0-9]{40})#\1"', lock))
    if len(revisions) != 1:
        raise ValueError('The Agent must pin exactly one Adam SDK revision')
    sdk = root / 'sdk.git'
    fetch(sdk, 'oss-adam', revisions.pop(), bare=True)
    config = root / 'gitconfig'
    subprocess.run(['git', 'config', '--file', str(config), 'url.file://' + str(sdk) + '.insteadOf',
                    'https://github.com/gethamster/adam.git'], check=True)
    return source


if __name__ == '__main__':
    os.environ['GIT_TERMINAL_PROMPT'] = '0'
    prepare(json.loads(sys.argv[1]), Path(sys.argv[2]).resolve())
