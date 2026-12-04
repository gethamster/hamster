#!/usr/bin/env python3
"""Initialize and supervise installation-owned dependency preparation services."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tarfile
import time


def digest(path):
    value = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def private(path, value):
    temporary = path.with_suffix('.partial')
    descriptor = os.open(temporary, os.O_CREAT | os.O_TRUNC | os.O_WRONLY, 0o600)
    with os.fdopen(descriptor, 'w') as stream:
        json.dump(value, stream, sort_keys=True)
    temporary.replace(path)


def initialize(args):
    root = Path(__file__).resolve().parent
    binding = json.loads((root / 'installation.json').read_text())
    runtime = binding['runtime'].copy()
    state = args.state / 'config/dependency-preparation'
    state.mkdir(parents=True, exist_ok=True, mode=0o700)
    import preparation_python
    python = str(preparation_python.unpack(root / binding['python']['archive'], binding['python'], state))
    token_file = state / 'tokens.json'
    tokens = json.loads(token_file.read_text()) if token_file.exists() else {'api': secrets.token_urlsafe(32), 'preparation': secrets.token_urlsafe(32)}
    private(token_file, tokens)
    worker = root / runtime.pop('worker_archive')
    if digest(worker) != runtime.pop('worker_archive_sha256'):
        raise ValueError('Linux worker archive differs from its installation pin')
    destination = state / ('worker-' + runtime['worker_sha256'])
    with tarfile.open(worker, 'r:') as archive:
        entries = archive.getmembers()
        if len(entries) != 1 or entries[0].name != 'bin/releases' or not entries[0].isfile() or entries[0].size > 512 * 1024**2:
            raise ValueError('Invalid Linux worker archive')
        if not destination.exists():
            with archive.extractfile(entries[0]) as source:
                fd = os.open(destination.with_suffix('.partial'), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o700)
                with os.fdopen(fd, 'wb') as output:
                    while data := source.read(1024 * 1024): output.write(data)
            destination.with_suffix('.partial').replace(destination)
    if digest(destination) != runtime['worker_sha256']:
        raise ValueError('Linux worker differs from its installation pin')
    runtime['worker_binary'] = str(destination)
    runtime['preparation_module'] = str(root / runtime['preparation_module'])
    if digest(Path(runtime['preparation_module'])) != runtime['preparation_sha256']:
        raise ValueError('Preparation implementation differs from its installation pin')
    prepared = json.loads((args.state / 'config/sandbox/prepared.json').read_text())
    image = prepared['thread_image']
    index = json.loads((args.images / 'images.json').read_text())['thread-minion']
    # Docker names the image by its configuration ID, or by its manifest digest in the
    # containerd store.
    if image not in (index['id'], index.get('manifest')):
        raise ValueError('Preparation base differs from the active standard thread image')
    archive = (args.images / index['file']).resolve()
    if not archive.is_relative_to(args.images.resolve()):
        raise ValueError('Base image archive is outside the installed image package')
    runtime['base_image_archive'] = str(archive)
    runtime['base_image_sha256'] = digest(archive)
    runtime['docker_context'] = subprocess.check_output(['docker', 'context', 'show'], text=True).strip()
    inspect = ['docker', 'image', 'inspect', '--format', '{{.Os}}/{{.Architecture}}', image]
    try:
        actual = subprocess.check_output(inspect, text=True, stderr=subprocess.DEVNULL).strip()
    except subprocess.CalledProcessError:
        # A local install leaves the thread image unloaded until something needs it.
        subprocess.run(['docker', 'load', '--quiet', '--input', str(archive)], check=True, stdout=subprocess.DEVNULL)
        actual = subprocess.check_output(inspect, text=True).strip()
    if actual != runtime['platform']:
        raise ValueError('Preparation worker differs from the standard thread platform')
    url = 'http://127.0.0.1:' + str(args.port)
    private(state / 'scopes.json', [])
    private(state / 'controller.json', {'api_url': url, 'api_token_env': 'RELEASES_API_TOKEN', 'runtime': runtime})
    private(state / 'service.json', {'releases': str(args.releases), 'controller': str(root / binding['controller']),
                                   'studio_url': args.studio_url, 'port': args.port, 'python': python})
    private(state / 'studio-env.json', {
        'STUDIO_DEPENDENCY_PREPARATION_URL': url,
        'STUDIO_DEPENDENCY_PREPARATION_TOKEN': tokens['preparation'],
        'STUDIO_DEPENDENCY_PREPARATION_SCRIPT': str(root / 'preparation.py'),
        'STUDIO_DEPENDENCY_PYTHON': python,
        'STUDIO_DEPENDENCY_RUNTIMES_JSON': json.dumps([{
            'platform': runtime['platform'], 'base_image': image,
            'implementation': runtime['preparation_sha256'], 'base_archive_sha256': runtime['base_image_sha256'], 'toolchains': {}}]),
    })


def serve_unavailable(port):
    """Answer 503: Studio then installs thread dependencies the ordinary way."""
    from http.server import BaseHTTPRequestHandler, HTTPServer
    class Unavailable(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(503); self.end_headers()
        def log_message(self, *_): pass
    HTTPServer(('127.0.0.1', port), Unavailable).serve_forever()


def serve(args):
    state = args.state / 'config/dependency-preparation'
    config = json.loads((state / 'service.json').read_text())
    if config.get('unavailable'):
        serve_unavailable(config['port'])
        return
    tokens = json.loads((state / 'tokens.json').read_text())
    environment = {key: os.environ[key] for key in ('PATH', 'HOME', 'TMPDIR', 'LANG') if key in os.environ}
    # The controller runs from the verified Studio artifact: bytecode written beside it
    # would change that artifact, and the next start or update refuses it.
    environment['PYTHONDONTWRITEBYTECODE'] = '1'
    environment.update(RELEASES_API_TOKEN=tokens['preparation'], RELEASES_PREPARATION_TOKEN=tokens['preparation'],
                       RELEASES_SOURCE_BROKER_URL=config['studio_url'].rstrip('/') + '/internal/managed-releases')
    children = []
    stopping = False
    def stop(*_):
        nonlocal stopping
        stopping = True
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    try:
        children.append(subprocess.Popen([config['releases'], 'managed-serve', '--bind', '127.0.0.1:' + str(config['port']),
            '--database', str(state / 'releases.sqlite'), '--scopes', str(state / 'scopes.json'),
            '--artifact-spool', str(state / 'artifacts')], env=environment))
        import socket
        deadline = time.monotonic() + 30
        while True:
            try:
                with socket.create_connection(('127.0.0.1', config['port']), timeout=1): break
            except OSError:
                if children[0].poll() is not None and not stopping:
                    # This Releases cannot serve preparation (an older build refuses its
                    # settings). Preparation is optional: never let it stop the installation.
                    print('Dependency preparation is unavailable: Releases exited before it was ready', file=sys.stderr, flush=True)
                    children.clear()
                    signal.signal(signal.SIGTERM, signal.SIG_DFL)  # the supervisor's stop ends it at once
                    signal.signal(signal.SIGINT, signal.SIG_DFL)
                    serve_unavailable(config['port'])
                    return
                if stopping or time.monotonic() >= deadline:
                    raise RuntimeError('Preparation service did not become ready')
                time.sleep(.1)
        environment['RELEASES_API_TOKEN'] = tokens['preparation']
        environment.pop('RELEASES_PREPARATION_TOKEN')
        children.append(subprocess.Popen([config['python'], '-B', config['controller'], '--config', str(state / 'controller.json'),
                                         '--state', str(state / 'workers')], env=environment))
        while not stopping and all(child.poll() is None for child in children): time.sleep(.2)
        if not stopping: raise RuntimeError('Preparation service exited; supervisor will restart it')
    finally:
        for child in children:
            if child.poll() is None: child.terminate()
        for child in children:
            try: child.wait(timeout=20)
            except subprocess.TimeoutExpired: child.kill(); child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['initialize', 'serve'])
    parser.add_argument('--state', type=Path, required=True)
    parser.add_argument('--releases', type=Path)
    parser.add_argument('--images', type=Path)
    parser.add_argument('--studio-url')
    parser.add_argument('--port', type=int, default=17424)
    args = parser.parse_args()
    if args.action == 'initialize':
        try: initialize(args)
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            state = args.state / 'config/dependency-preparation'
            state.mkdir(parents=True, exist_ok=True, mode=0o700)
            private(state / 'service.json', {'unavailable': type(error).__name__, 'port': args.port})
            private(state / 'studio-env.json', {'STUDIO_DEPENDENCY_RUNTIMES_JSON': '[]'})
            print('Dependency preparation unavailable (' + str(error) + '); threads install normally. Retry installation startup after repairing its preparation resources.', file=__import__('sys').stderr)
    else: serve(args)

if __name__ == '__main__': main()
