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


if __name__ == '__main__':
    unittest.main()
