#!/usr/bin/env python3
"""Two Studio builds on one Mac share a build cache: the second waits its turn instead of failing."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent

# One producer run as a separate process: optionally wait for the Studio cache turn, then take the
# producer's own cache lock exactly as native-local-darwin-build.py does (without waiting) and hold
# it for a while, as a build would. Prints when it held the cache (wall clock, comparable across
# processes), or the error it met.
RUN = r'''
import fcntl, importlib.util, json, sys, time
from pathlib import Path
spec = importlib.util.spec_from_file_location('managed_studio', sys.argv[1])
studio = importlib.util.module_from_spec(spec)
spec.loader.exec_module(studio)
target, wait, hold = Path(sys.argv[2]), sys.argv[3] == 'turn', float(sys.argv[4])

def build():
    target.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (target / '.mac-component-build.lock').open('a+') as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        start = time.time()
        print('holding', flush=True)
        time.sleep(hold)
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
    return subprocess.Popen([sys.executable, '-c', RUN, str(SCRIPTS / 'managed-studio.py'), str(target), mode,
                             str(hold)], cwd=SCRIPTS, stdout=subprocess.PIPE, text=True)


def concurrent(target, mode):
    """Start a first build, and a second once the first holds the cache. Return both results."""
    first = start(target, mode, 1.5)
    processes = [first]
    try:
        if first.stdout.readline().strip() != 'holding':
            raise AssertionError('first build never held the cache')
        processes.append(start(target, mode, 0.1))
        results = []
        for process in processes:
            output, _ = process.communicate(timeout=60)
            results.append(json.loads(output.strip().splitlines()[-1]))
        return results
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
            process.wait()
            process.stdout.close()


class StudioCacheTurnTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix='managed-studio-test-')).resolve()
        self.target = self.root / 'cache' / 'studio-target'

    def tearDown(self):
        subprocess.run(['rm', '-rf', str(self.root)], check=True)

    def test_without_a_turn_the_second_build_fails_on_the_busy_cache(self):
        # The failure seen on the Mac builder: 22 darwin Studio builds, 6 to 15 December 2026.
        first, second = concurrent(self.target, 'direct')
        self.assertIn('end', first)
        self.assertEqual(second, {'error': 'BlockingIOError'})

    def test_concurrent_builds_take_turns_instead_of_failing(self):
        first, second = concurrent(self.target, 'turn')
        self.assertIn('end', first, first)
        self.assertIn('start', second, second)
        self.assertGreaterEqual(second['start'], first['end'])

    def test_turn_does_not_collide_with_the_producers_own_lock(self):
        # flock on one file through two descriptors of one process conflicts, so the turn must
        # use its own lock file: a single build inside its turn still takes the producer's lock.
        first, second = concurrent(self.target, 'turn')
        self.assertNotIn('error', first)
        self.assertNotIn('error', second)
        self.assertTrue((self.target / '.studio-producer.lock').is_file())
        self.assertFalse(self.target.stat().st_mode & 0o022)


if __name__ == '__main__':
    unittest.main()
