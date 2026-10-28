#!/usr/bin/env python3
"""Local host lifecycle owner for ADR 0005 thread minions on OpenShell.

The owner holds the System lifecycle bearer and OpenShell gateway configuration;
neither enters a workload. Adam's adam-openshell-thread owns provider generations.
Each start uploads only that generation's binding, derived key and public CA.
It records provider identities and timings without credentials or transcripts.
"""
import argparse
import datetime
import json
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

MINION_PORT = 18785


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


class Owner:
    def __init__(self, args):
        self.args = args
        self.root = args.runtime.resolve()
        foundation = args.foundation_runtime.resolve()
        self.secret = json.loads((foundation / 'mcp-service.env.json').read_text())['ADAM_FOUNDRY_SERVICE_SECRET']
        self.ca = foundation / 'mcp-tls/ca.pem'
        self.openshell = {
            'cli': str(args.openshell_cli.resolve()), 'gateway': args.gateway,
            'config-home': str(foundation / 'config'), 'state-home': str(foundation / 'state'),
            'tls-dir': str(foundation / 'tls'), 'image': args.image}
        self.cli_env = {'PATH': '/usr/bin:/bin:/usr/sbin:/sbin',
                        'XDG_CONFIG_HOME': self.openshell['config-home'],
                        'XDG_STATE_HOME': self.openshell['state-home'],
                        'OPENSHELL_LOCAL_TLS_DIR': self.openshell['tls-dir']}
        self.execution = json.loads((self.root / 'execution.json').read_text())
        self.state_path = self.root / 'owner-state.json'
        self.state = json.loads(self.state_path.read_text()) if self.state_path.exists() else {}
        self.journal = self.root / 'owner-journal.jsonl'
        self.forwards = {}

    def record(self, **event):
        event['at'] = now()
        with self.journal.open('a') as journal:
            journal.write(json.dumps(event) + '\n')
        print(json.dumps(event), flush=True)

    def save(self):
        temporary = self.state_path.with_suffix('.tmp')
        temporary.write_text(json.dumps(self.state, indent=2))
        temporary.chmod(0o600)
        temporary.replace(self.state_path)

    def api(self, body):
        request = urllib.request.Request(
            f'http://127.0.0.1:{self.args.system_port}/internal/team/minions/lifecycle',
            data=json.dumps(body).encode(), method='POST',
            headers={'Authorization': 'Bearer ' + self.secret, 'Content-Type': 'application/json'})
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return json.loads(response.read())
        except urllib.error.HTTPError as error:
            raise RuntimeError(f'lifecycle {body["action"]} returned {error.code}') from None

    def thread(self, action, *rest, image=None):
        command = [str(self.args.thread_cli.resolve()), action]
        for key, value in self.openshell.items():
            command += ['--' + key, image if key == 'image' and image else value]
        result = subprocess.run(command + list(rest), env=self.cli_env, capture_output=True, text=True, timeout=300)
        if result.returncode != 0:
            raise RuntimeError(f'adam-openshell-thread {action} failed: {result.stderr.strip()[:300]}')
        return json.loads(result.stdout)

    def cli(self, *args):
        result = subprocess.run([self.openshell['cli'], '--color', 'never', '-g', self.args.gateway, *args],
                                env=self.cli_env, capture_output=True, text=True, timeout=120)
        if result.returncode != 0:
            raise RuntimeError(f'openshell {args[0]} {args[1]} failed ({result.returncode})')
        return result.stdout

    def forward(self, name, port):
        self.unforward(name)
        log = (self.root / f'forward-{name}.log').open('ab')
        process = subprocess.Popen([self.openshell['cli'], '-g', self.args.gateway, 'forward', 'service',
                                    name, '--target-port', str(MINION_PORT), '--local', f'127.0.0.1:{port}'],
                                   env=self.cli_env, stdout=log, stderr=subprocess.STDOUT)
        self.forwards[name] = process
        record = next(r for r in self.state.values() if r['name'] == name)
        record['forwardPid'] = process.pid
        self.save()

    def unforward(self, name):
        process = self.forwards.pop(name, None)
        if process:
            process.terminate()
            process.wait(timeout=10)
            return
        # A previous owner process may have exited; stop only its exact recorded forward.
        record = next((r for r in self.state.values() if r['name'] == name), {})
        pid = record.get('forwardPid')
        if pid:
            command = subprocess.run(['ps', '-o', 'command=', '-p', str(pid)], capture_output=True, text=True).stdout
            if f'forward service {name} ' in command:
                os.kill(pid, 15)
                time.sleep(0.5)

    def provision_workspace(self, work):
        """One team knowledge workspace per project, serving Chief sessions (ADR 0006)."""
        key = 'workspace:' + work['projectId']
        prior = self.state.get(key)
        if prior and not work.get('replacing'):
            raise RuntimeError('workspace already has a provider record; reconcile explicitly')
        if prior and prior.get('sandboxId'):
            # A lost agent in a surviving sandbox (e.g. after a gateway restart):
            # the next generation boots in place, keeping its identity and drafts.
            try:
                self.ensure_model_provider(key)
                environment = self.thread('wake', '--name', prior['name'], '--sandbox-id', prior['sandboxId'],
                                          '--generation', str(prior.get('providerGeneration', prior['generation'])))
            except RuntimeError as error:
                self.record(event='workspace_in_place_unavailable', projectId=work['projectId'], error=str(error)[:200])
            else:
                return self.boot_workspace(work, prior['name'], prior['port'], environment)
        if prior:
            # Replacement after a recorded loss: new provider identity, retained drafts.
            self.unforward(prior['name'])
            replaced = prior.pop('replaced', []) + [prior]
        name = 'tw-' + work['projectId'].replace('-', '')[:12] + (f'-{work["generation"] + 1}' if prior else '')
        port = self.args.first_port + 40 + len([k for k in self.state if k.startswith('workspace:')]) + (work['generation'] if prior else 0)
        self.state[key] = {'name': name, 'port': port, 'kind': 'workspace',
                           'replaced': replaced if prior else [],
                           'modelProvider': self.has_provider('anthropic')}
        self.save()
        environment = self.thread('create', '--name', name, '--policy', str(self.args.workspace_policy.resolve()),
                                  '--provider', 'anthropic', '--', '/usr/local/bin/system-minion-entry',
                                  '/usr/local/bin/system-agent', image=self.args.workspace_image)
        self.record(event='workspace_created', projectId=work['projectId'], sandboxName=name,
                    sandboxId=environment['sandboxId'], generation=environment['generation'], image=self.args.workspace_image)
        self.boot_workspace(work, name, port, environment)

    def has_provider(self, name):
        return any(line.split()[:1] == [name] for line in self.cli('provider', 'list').splitlines())

    def phase(self, name):
        rows = [line.split() for line in self.cli('sandbox', 'list').splitlines()]
        return next((row[-1] for row in rows if row[:1] == [name]), None)

    def wait_phase(self, name, what, reached, seconds=120):
        deadline = time.monotonic() + seconds
        while not reached(self.phase(name)):
            if time.monotonic() > deadline:
                raise RuntimeError(f'sandbox {name} did not become {what}')
            time.sleep(1)

    def ensure_model_provider(self, key):
        """A workspace created before the model key existed lacks it. Its entry process
        hands its own environment to Chief, so attach the provider and restart the
        sandbox (keeping its files) once, before the next generation boots."""
        record = self.state[key]
        if record.get('modelProvider') or not self.has_provider('anthropic'):
            return
        name = record['name']
        attached = self.cli('sandbox', 'provider', 'list', name)
        if not any(line.split()[:1] == ['anthropic'] for line in attached.splitlines()):
            self.cli('sandbox', 'provider', 'attach', name, 'anthropic', '--wait')
        self.cli('sandbox', 'stop', name)
        self.wait_phase(name, 'stopped', lambda phase: phase not in ('Ready', 'Stopping'))
        self.cli('sandbox', 'start', name)
        self.wait_phase(name, 'ready', lambda phase: phase == 'Ready')
        record['modelProvider'] = True
        self.save()
        self.record(event='workspace_provider_attached', sandboxName=name, provider='anthropic')

    def boot_workspace(self, work, name, port, environment):
        key = 'workspace:' + work['projectId']
        started = time.monotonic()
        self.forward(name, port)
        # System's workspace generation is monotonic across replacements; a new
        # provider identity restarts its own generation at 1 (kept in the journal).
        environment['providerGeneration'] = environment['generation']
        environment['generation'] = work['generation'] + 1
        activation = self.api({'action': 'workspace_activate', 'projectId': work['projectId'],
                               'generation': environment['generation'], 'sandboxId': environment['sandboxId'],
                               'sandboxName': name, 'routeUrl': f'http://127.0.0.1:{port}/'})
        activation['threadId'] = None
        activation['workspaceId'] = work['projectId']
        self.boot(name, environment, activation, kind='workspace')
        self.healthy(port)
        self.api({'action': 'workspace_ready', 'projectId': work['projectId'], 'generation': environment['generation']})
        self.state[key].update(sandboxId=environment['sandboxId'], generation=environment['generation'],
                               providerGeneration=environment['providerGeneration'], bindingId=activation['bindingId'])
        self.save()
        self.record(event='workspace_ready', projectId=work['projectId'], sandboxName=name,
                    sandboxId=environment['sandboxId'], generation=environment['generation'],
                    providerGeneration=environment['providerGeneration'],
                    bindingId=activation['bindingId'], seconds=round(time.monotonic() - started, 2))

    def boot(self, name, environment, activation, kind='thread'):
        values = {
            'ADAM_FOUNDRY_SERVICE_SECRET': activation['key'],
            'ADAM_FOUNDRY_TOOLS_URL': self.args.ingress_url,
            'ADAM_PUBLIC_URL': f'http://127.0.0.1:{MINION_PORT}',
            'ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON': json.dumps(self.execution),
        }
        binding = {'bindingId': activation['bindingId'], 'kind': kind, 'threadId': activation['threadId'],
                   'workspaceId': activation['workspaceId'], 'provider': 'openshell',
                   'sandboxId': environment['sandboxId'], 'sandboxName': name,
                   'generation': environment['generation'],
                   'caFile': '/sandbox/.system-minion/current/ca.pem'}
        with tempfile.TemporaryDirectory(dir=self.root) as directory:
            directory = Path(directory)
            (directory / 'minion.env').write_text(''.join(f'{k}={shlex.quote(v)}\n' for k, v in values.items()))
            (directory / 'binding.json').write_text(json.dumps(binding))
            (directory / 'ca.pem').write_bytes(self.ca.read_bytes())
            files = ['ca.pem', 'binding.json', 'minion.env']
            record = self.state.get(activation['threadId'] or '', {})
            codex = self.root / 'credentials' / record.get('memberId', '-') / 'codex-auth.json'
            if kind == 'thread' and environment['generation'] == 1 and codex.is_file():
                # Only the first generation: Codex refreshes its sign-in in the sandbox afterwards.
                (directory / 'codex-auth.json').write_bytes(codex.read_bytes())
                files.append('codex-auth.json')
            (directory / 'ready').write_text(str(environment['generation']))
            for file in directory.iterdir():
                file.chmod(0o600)
            # The ready marker is uploaded last; the entry consumes this boot once.
            for file in files + ['ready']:
                self.cli('sandbox', 'upload', name, str(directory / file),
                         f'/sandbox/.system-minion/boot/{file}', '--no-git-ignore')

    def healthy(self, port, attempts=240):
        for _ in range(attempts):
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{port}/healthz', timeout=2):
                    return
            except urllib.error.HTTPError:
                return
            except (OSError, urllib.error.URLError):
                time.sleep(0.5)
        raise RuntimeError('minion did not become ready')

    def start(self, work, environment):
        thread = work['threadId']
        record = self.state[thread]
        started = time.monotonic()
        self.forward(record['name'], record['port'])
        activation = self.api({'action': 'activate', 'threadId': thread,
                               'generation': environment['generation'],
                               'sandboxId': environment['sandboxId'], 'sandboxName': record['name'],
                               'routeUrl': f'http://127.0.0.1:{record["port"]}/'})
        self.boot(record['name'], environment, activation)
        self.healthy(record['port'])
        self.api({'action': 'ready', 'threadId': thread, 'generation': environment['generation']})
        record.update(sandboxId=environment['sandboxId'], generation=environment['generation'],
                      bindingId=activation['bindingId'])
        self.save()
        self.record(event='ready', threadId=thread, sandboxName=record['name'],
                    sandboxId=environment['sandboxId'], generation=environment['generation'],
                    bindingId=activation['bindingId'], seconds=round(time.monotonic() - started, 2))

    def provision(self, work):
        thread = work['threadId']
        if thread in self.state:
            raise RuntimeError('thread already has a provider record; reconcile explicitly')
        name = 'tm-' + thread.replace('-', '')[:12]
        port = self.args.first_port + len(self.state)
        self.state[thread] = {'name': name, 'port': port, 'workspaceId': work['workspaceId']}
        self.save()
        # Coding sessions bill the member who started the thread (ADR 0006).
        providers = ['--provider', 'anthropic']
        member = 'claude-sub-' + work['actorId'].replace('-', '')[:12]
        if member in self.cli('provider', 'list'):
            providers += ['--provider', member]
        environment = self.thread('create', '--name', name, '--policy', str(self.args.policy.resolve()),
                                  *providers, '--', '/usr/local/bin/system-minion-entry')
        record = self.state[thread]
        record['claudeSubscription'] = member if len(providers) > 2 else None
        record['codexSignIn'] = (self.root / 'credentials' / work['actorId'] / 'codex-auth.json').is_file()
        record['memberId'] = work['actorId']
        self.save()
        self.record(event='created', threadId=thread, sandboxName=name, sandboxId=environment['sandboxId'],
                    generation=environment['generation'], image=self.args.image,
                    claudeSubscription=record['claudeSubscription'], codexSignIn=record['codexSignIn'])
        self.start(work, environment)

    def wake(self, work):
        record = self.state[work['threadId']]
        if record.get('sandboxId') != work['sandboxId']:
            raise RuntimeError('System and owner sandbox identities differ')
        environment = self.thread('wake', '--name', record['name'], '--sandbox-id', record['sandboxId'],
                                  '--generation', str(work['generation']))
        self.record(event='woke', threadId=work['threadId'], sandboxId=environment['sandboxId'],
                    previousGeneration=work['generation'], generation=environment['generation'])
        self.start(work, environment)

    def stop(self, work):
        thread, generation = work['threadId'], work['generation']
        record = self.state[thread]
        self.api({'action': 'acknowledge', 'threadId': thread, 'generation': generation})
        self.unforward(record['name'])
        environment = self.thread('stop', '--name', record['name'], '--sandbox-id', record['sandboxId'],
                                  '--generation', str(generation))
        receipt = self.api({'action': 'stopped', 'threadId': thread, 'generation': generation,
                            'sandboxId': record['sandboxId']})
        self.record(event='stopped', threadId=thread, sandboxId=record['sandboxId'], generation=generation,
                    phase=environment['phase'], draftCheckpoint=receipt['draftCheckpoint'])

    def recover_workspace(self, project, record):
        """A restarted sandbox waits for a new boot; record the old generation lost."""
        try:
            self.healthy(record['port'], attempts=20)
            return
        except RuntimeError:
            pass
        try:
            self.api({'action': 'workspace_lost', 'projectId': project, 'generation': record['generation'],
                      'reason': 'workspace agent not serving after owner restart'})
            self.record(event='workspace_lost', projectId=project, generation=record['generation'])
        except RuntimeError as error:
            self.record(event='workspace_recovery_pending', projectId=project, error=str(error)[:200])

    def run(self):
        for thread, record in ([] if self.args.no_restore else list(self.state.items())):
            # Restarted owner: re-establish forwards for generations still serving.
            if record.get('generation'):
                try:
                    phase = json.loads(self.cli('sandbox', 'get', record['name'], '-o', 'json'))['phase']
                except RuntimeError:
                    continue
                if phase == 'Ready':
                    self.forward(record['name'], record['port'])
                if record.get('kind') == 'workspace':
                    self.recover_workspace(thread.removeprefix('workspace:'), record)
        while True:
            try:
                pending = self.api({'action': 'pending'})['work']
            except (OSError, RuntimeError) as error:
                # System may be restarting; its durable requests remain pending.
                self.record(event='poll_unavailable', error=str(error)[:200])
                time.sleep(max(self.args.interval, 2))
                continue
            for work in pending:
                try:
                    getattr(self, work['action'])(work)
                except Exception as error:  # Keep the journal; System retains the request.
                    self.record(event='failed', action=work['action'], threadId=work.get('threadId') or work.get('projectId'),
                                error=str(error)[:300])
            time.sleep(self.args.interval)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runtime', type=Path, required=True)
    parser.add_argument('--foundation-runtime', type=Path, required=True)
    parser.add_argument('--openshell-cli', type=Path, required=True)
    parser.add_argument('--thread-cli', type=Path, required=True, help='Adam adam-openshell-thread binary')
    parser.add_argument('--image', required=True, help='Immutable minion image digest')
    parser.add_argument('--policy', type=Path, required=True)
    parser.add_argument('--workspace-image', help='Immutable team workspace (Chief) image digest')
    parser.add_argument('--workspace-policy', type=Path)
    parser.add_argument('--system-port', type=int, required=True)
    parser.add_argument('--gateway', default='local-foundation', help='Registered OpenShell gateway name')
    parser.add_argument('--ingress-url', default='https://host.docker.internal:18793/')
    parser.add_argument('--first-port', type=int, default=18810)
    parser.add_argument('--interval', type=float, default=1.0)
    parser.add_argument('--no-restore', action='store_true',
                        help='Do not re-establish forwards on start (e.g. a competing owner)')
    args = parser.parse_args()
    if not args.image.startswith('sha256:') or len(args.image) != 71:
        parser.error('Use the immutable image ID.')
    os.umask(0o077)
    Owner(args).run()


if __name__ == '__main__':
    main()
