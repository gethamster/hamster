#!/usr/bin/env python3
"""Choose which Check workflow jobs a diff must run.

A pull request or push runs a job for its own paths and for shared inputs:
the root Cargo.toml and Cargo.lock, the identity and provider crates those
jobs compile, toolchain and Cargo config, and this workflow. A manual run,
or a diff with no base commit, runs every application job. Unclassified
paths do too. Documentation and workflows other than check.yml do not start
application jobs. Jobs that do run on main still save rust-cache as before.
"""

import os
from pathlib import Path
import subprocess
import sys

JOBS = (
    'native_macos',
    'system_runtime',
    'studio_runtime',
    'studio_database',
    'agent_runtime',
    'sandbox_access',
    'model_broker',
)

# Exact files the release-tools job validates. Kept in sync with check.yml.
RELEASE_PATHS = frozenset({
    'distribution/tracks.json',
    'distribution/install.sh',
    'docs/release-tracks.md',
    '.github/workflows/release-tracks.yml',
    'scripts/release-track-automation.py',
    'scripts/update-release-tracks.py',
    'scripts/test_release_test_manager.py',
    'scripts/release-public-smoke.mjs',
    'scripts/release-public-smoke.test.mjs',
    'scripts/update-release-tracks-test.py',
    'scripts/release_production_tests.py',
    'scripts/release_production_tests_test.py',
    'scripts/mirror-public-releases.py',
    'scripts/public_release_mirror_test.py',
    'scripts/release_tenant_setup.py',
    'scripts/release_fixture_kubernetes.py',
    'scripts/test_release_fixture_kubernetes.py',
    'scripts/test_release_tenant_setup.py',
})

# Inputs that can change the result of every application job.
SHARED = frozenset({
    'Cargo.toml',
    'Cargo.lock',
    '.github/workflows/check.yml',
    'scripts/check_scope.py',
    'scripts/check_scope_test.py',
    'rust-toolchain',
    'rust-toolchain.toml',
})

BRIDGE_SHARED = frozenset({
    '.github/workflows/check.yml',
    'scripts/check_scope.py',
    'scripts/check_scope_test.py',
})

# Agent files Studio's tests read to pin Studio's copies: the reserved preview ports
# (preview.rs RESERVED and the constants it names), the runtime capabilities
# (client.rs) and the delivery branch name (instructions.md). A change to them runs
# Studio's tests as well as the agent's.
STUDIO_PINNED_AGENT_PATHS = frozenset({
    'apps/agent/src/preview.rs',
    'apps/agent/src/minion_owner/mod.rs',
    'apps/agent/src/system_relay.rs',
    'apps/agent/src/client.rs',
    'apps/agent/delivery/instructions.md',
})

SYSTEM_TREES = (
    'packages/system',
    'apps/cli',
    'tests',
    'distribution',
    'delivery',
    'discovery',
    'foundations',
    'sandboxes',
    'releases',
    'signals',
    'contracts',
    'examples',
    '.system',
    'scripts',
)


def under(path, root):
    return path == root or path.startswith(root + '/')


def zero_sha(sha):
    return not sha or set(sha) == {'0'}


def ignored(path):
    """Paths this workflow does not compile or execute."""
    if path in STUDIO_PINNED_AGENT_PATHS:
        return False
    if path.endswith('.md') or path.startswith(('docs/', '.agents/', '.claude/skills/')):
        return True
    return path.startswith('.github/') and path != '.github/workflows/check.yml'


def native_related(path):
    if under(path, 'packages/system') or under(path, 'packages/identity') or under(path, 'apps/cli'):
        return True
    if under(path, 'apps/studio/deploy/identity'):
        return True
    if path == 'distribution/tracks.json' or under(path, 'distribution/native'):
        return True
    return path.startswith(('scripts/native', 'scripts/portable-native', 'scripts/track_catalog'))


def affected(path):
    """Jobs that execute or compile this path. Empty means the path is unclassified."""
    if path in SHARED or under(path, '.cargo'):
        return set(JOBS)
    jobs = set()
    if under(path, 'packages/identity'):
        jobs.update(('system_runtime', 'native_macos', 'studio_runtime', 'studio_database',
                     'agent_runtime', 'sandbox_access'))
    if under(path, 'packages/provider-library'):
        # Root `cargo test` and Studio/sandbox compile this crate. The macOS
        # job only tests system libs, which do not depend on it.
        jobs.update(('system_runtime', 'studio_runtime', 'studio_database', 'sandbox_access'))
    if (under(path, 'apps/studio/server') or under(path, 'apps/studio/scripts')
            or path == 'apps/studio/web/chatgpt-view-version'):
        jobs.update(('studio_runtime', 'studio_database'))
    elif under(path, 'apps/studio/web'):
        jobs.add('studio_runtime')
    elif under(path, 'apps/studio'):
        jobs.update(('studio_runtime', 'system_runtime'))
        if under(path, 'apps/studio/deploy/identity'):
            jobs.add('native_macos')
    if (under(path, 'apps/agent/extensions/sandbox-network-profile')
            or under(path, 'apps/agent/extensions/sandbox-placement-policy')):
        jobs.update(('agent_runtime', 'sandbox_access'))
    elif under(path, 'apps/agent/extensions/model-federation'):
        jobs.update(('agent_runtime', 'model_broker'))
    elif under(path, 'apps/agent'):
        jobs.add('agent_runtime')
        if path in STUDIO_PINNED_AGENT_PATHS:
            jobs.add('studio_runtime')
    if under(path, 'packages/dependency-preparation'):
        jobs.update(('agent_runtime', 'studio_runtime', 'system_runtime'))
    if under(path, 'packages/sandbox-access') or under(path, 'packages/sandbox-credential-relay'):
        jobs.add('sandbox_access')
    if under(path, 'packages/model-broker'):
        jobs.add('model_broker')
    if under(path, 'packages/sandbox-preview'):
        jobs.add('system_runtime')
    if any(under(path, root) for root in SYSTEM_TREES):
        jobs.add('system_runtime')
    if native_related(path):
        jobs.add('native_macos')
    return jobs


def classify(paths, event_name, base_sha):
    """Return job flags. Manual runs and an unknown base run every application job."""
    full = event_name == 'workflow_dispatch' or zero_sha(base_sha)
    flags = {job: full for job in JOBS}
    flags['bridge'] = full
    release_tools = False
    for path in paths:
        if not path:
            continue
        if path in RELEASE_PATHS:
            release_tools = True
        if full or path in RELEASE_PATHS or ignored(path):
            continue
        if under(path, 'delivery/bridge') or path in BRIDGE_SHARED:
            flags['bridge'] = True
        jobs = affected(path)
        if not jobs:
            jobs = set(JOBS)
        for job in jobs:
            flags[job] = True
    flags['release_tools'] = release_tools
    flags['application'] = any(flags[job] for job in JOBS)
    return flags


def changed_paths(base, head):
    output = subprocess.check_output(
        ['git', 'diff', '--no-renames', '--name-only', '-z', base, head])
    subprocess.run(['git', 'diff', '--check', base, head], check=True)
    paths = [path for path in output.decode().split('\0') if path]
    for path in paths:
        file = Path(path)
        if file.name == 'SKILL.md' and file.is_file() and path.startswith('.agents/'):
            text = file.read_text()
            if not (text.startswith('---\n') and '\nname:' in text):
                raise SystemExit(f'{path} is missing skill front matter')
    return paths


def main():
    event_name = os.environ.get('EVENT_NAME', 'pull_request')
    base = os.environ.get('BASE_SHA', '')
    head = os.environ.get('HEAD_SHA', 'HEAD')
    paths = [] if zero_sha(base) else changed_paths(base, head)
    flags = classify(paths, event_name, base)
    payload = ''.join(f'{key}={str(value).lower()}\n' for key, value in flags.items())
    print('Check scope: ' + ' '.join(f'{key}={str(value).lower()}' for key, value in flags.items()))
    output = os.environ.get('GITHUB_OUTPUT')
    if output:
        with open(output, 'a') as handle:
            handle.write(payload)
    else:
        sys.stdout.write(payload)


if __name__ == '__main__':
    main()
