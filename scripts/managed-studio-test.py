#!/usr/bin/env python3
"""Two Studio builds on one Mac share a build cache: the second waits its turn instead of failing.
The SRE source identity comes from its record, or from its bundle where no record is sent."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SCRIPTS = Path(__file__).resolve().parent

# One producer run as a separate process: optionally wait for the Studio cache turn, then take the
# producer's own cache lock exactly as native-local-darwin-build.py does (without waiting) and hold
# it as a build would: until the test writes a line ('hold'), or not at all ('brief'). Prints when it
# held the cache (wall clock, comparable across processes), or the error it met.
RUN = r'''
import fcntl, importlib.util, json, sys, time
from pathlib import Path
spec = importlib.util.spec_from_file_location('managed_studio', sys.argv[1])
studio = importlib.util.module_from_spec(spec)
spec.loader.exec_module(studio)
target, wait, hold = Path(sys.argv[2]), sys.argv[3] == 'turn', sys.argv[4] == 'hold'

def build():
    target.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (target / '.mac-component-build.lock').open('a+') as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        start = time.time()
        print('holding', flush=True)
        if hold:
            sys.stdin.readline()
        return start, time.time()

try:
    if wait:
        with studio.studio_cache_turn(target):
            start, end = build()
    else:
        start, end = build()
    print(json.dumps({'start': start, 'end': end}), flush=True)
except BlockingIOError as error:
    print(json.dumps({'error': type(error).__name__}), flush=True)
'''


def start(target, mode, hold):
    # The producer imports its sibling modules, so the run starts in this folder (not isolated).
    return subprocess.Popen([sys.executable, '-c', RUN, str(SCRIPTS / 'managed-studio.py'), str(target), mode, hold],
                            cwd=SCRIPTS, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)


def result(process):
    output, _ = process.communicate(timeout=60)
    return json.loads(output.strip().splitlines()[-1])


def concurrent(target, mode):
    """Start a build that holds the cache, then a second build; release the first only after the
    second either finished or is still waiting a second later. Return both results and whether
    the second was still waiting while the first held the cache."""
    first = start(target, mode, 'hold')
    processes = [first]
    try:
        if first.stdout.readline().strip() != 'holding':
            raise AssertionError('first build never held the cache')
        second = start(target, mode, 'brief')
        processes.append(second)
        try:
            second.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass
        waited = second.poll() is None
        first.stdin.write('release\n')
        first.stdin.flush()
        return result(first), result(second), waited
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
            process.wait()
            for stream in (process.stdin, process.stdout):
                if not stream.closed:
                    stream.close()


class StudioCacheTurnTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix='managed-studio-test-')).resolve()
        self.target = self.root / 'cache' / 'studio-target'

    def tearDown(self):
        subprocess.run(['rm', '-rf', str(self.root)], check=True)

    def test_without_a_turn_the_second_build_fails_on_the_busy_cache(self):
        # The failure seen on the Mac builder: 22 darwin Studio builds, 6 to 15 December 2026.
        first, second, waited = concurrent(self.target, 'direct')
        self.assertIn('end', first)
        self.assertFalse(waited)
        self.assertEqual(second, {'error': 'BlockingIOError'})

    def test_concurrent_builds_take_turns_instead_of_failing(self):
        # The turn uses its own lock file: flock on one file through two descriptors of one
        # process conflicts, so a turn on the producer's own lock file would fail every build.
        first, second, waited = concurrent(self.target, 'turn')
        self.assertTrue(waited)
        self.assertIn('end', first, first)
        self.assertIn('start', second, second)
        self.assertGreaterEqual(second['start'], first['end'])
        self.assertTrue((self.target / '.studio-producer.lock').is_file())
        self.assertFalse(self.target.stat().st_mode & 0o022)


class ControllerSourceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        # A copy of the script beside its own pins, as in a checkout.
        for name in ('scripts', 'distribution/dependency-preparation', 'inputs', 'sre'):
            (self.root / name).mkdir(parents=True)
        self.inputs = self.root / 'inputs'
        self.git('init', '--quiet')
        self.git('-c', 'user.name=test', '-c', 'user.email=test@example.org', 'commit', '--quiet', '--allow-empty', '-m', 'one')
        self.git('bundle', 'create', '--quiet', str(self.inputs / 'sre.bundle'), 'HEAD')
        self.commit, self.tree = self.git('rev-parse', 'HEAD', 'HEAD^{tree}').split()
        spec = importlib.util.spec_from_file_location('managed_studio_source', SCRIPTS / 'managed-studio.py')
        self.studio = importlib.util.module_from_spec(spec)
        sys.path.insert(0, str(SCRIPTS))
        self.addCleanup(sys.path.remove, str(SCRIPTS))
        spec.loader.exec_module(self.studio)

    def git(self, *arguments):
        return subprocess.check_output(['git', '-C', str(self.root / 'sre'), *arguments], text=True)

    def source(self, pin):
        (self.root / 'distribution/dependency-preparation/sources.json').write_text(json.dumps({'sre': {'commit': pin}}))
        with mock.patch.object(self.studio, '__file__', str(self.root / 'scripts/managed-studio.py')):
            return self.studio.controller_source(self.inputs)

    def test_a_record_is_used_unchanged(self):
        record = {'commit_sha': 'a' * 40, 'tree_sha': 'b' * 40, 'tenant_id': 'kept'}
        (self.inputs / 'sre.json').write_text(json.dumps(record))
        self.assertEqual(self.source('c' * 40), record)

    def test_without_a_record_the_pinned_bundle_names_it(self):
        expected = {'commit_sha': self.commit, 'tree_sha': self.tree}
        self.assertEqual(self.source(self.commit), expected)
        self.assertEqual(json.loads((self.inputs / 'sre.json').read_text()), expected)

    def test_a_bundle_of_another_commit_is_refused(self):
        with self.assertRaisesRegex(ValueError, 'differs from the installation source manifest'):
            self.source('c' * 40)
        self.assertFalse((self.inputs / 'sre.json').exists())


if __name__ == '__main__':
    unittest.main()
