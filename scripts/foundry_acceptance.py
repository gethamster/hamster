#!/usr/bin/env python3
"""Resumable real-agent acceptance for Foundry's Signals component.

Each command advances one durable stage. The private receipt contains source,
Run, checkpoint, release, and timing identities, never model output or tokens.
The initial model request requires --allow-model after Local Hello has quiesced.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

import local_stack
import local_system_promotion as promoter

PROJECT = 'system'
COMPONENT = 'signals'
SHA = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})\Z')
DIGEST = re.compile(r'[^@\s]+@sha256:[0-9a-f]{64}\Z')
KEY = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,31}\Z')
SAFE_FIELDS = ('intent_id', 'run_id', 'thread_id', 'brief_id', 'branch_ref',
               'state', 'commit_sha', 'head_commit_sha', 'head_sha', 'tree_sha',
               'validation_id', 'expected_main_head', 'merge_commit_sha',
               'validated_tree_sha', 'artifact_digest', 'preview_id', 'url',
               'idempotency_key', 'session_id', 'target_commit_sha',
               'revision_step_id', 'revision_source')
OBJECTIVE = (
    'In the Foundry system project, update the Signals Go service health endpoint '
    'in internal/signals/server.go to include JSON service:"signals" alongside '
    'status:"ok". Add a meaningful Go regression test for the response. Commit '
    'your change on this Run branch and preserve all other Signals behavior. '
    'Validate with docker build --target checks . because Go '
    'runs in the pinned Docker builder rather than the host sandbox. This is a '
    'bounded system-component change, not a new project.'
)
FEEDBACK = (
    'On this same Run branch, revise the Signals /healthz JSON response to also '
    'include contract:"foundry-v1". Extend the regression test to require the '
    'new field and preserve status and service. Commit the revision on this '
    'branch. Validate with docker build --target checks .; '
    'the host sandbox does not include Go.'
)


class AwaitingProgress(ValueError):
    """The durable stage is still running; retry observation, not submission."""


def require(condition, message):
    if not condition:
        raise ValueError(message)


def safe_identity(value):
    require(isinstance(value, dict), 'expected an object identity')
    return {name: value[name] for name in SAFE_FIELDS if name in value}


def pinned_images(recipe):
    lines = Path(recipe).read_text().splitlines()
    images = [match.group(1) for line in lines
              if (match := re.fullmatch(r'\s*FROM\s+(\S+)(?:\s+AS\s+\w+)?\s*', line, re.I))]
    require(len(images) >= 2 and images[0].startswith('golang@sha256:')
            and images[-1].startswith('gcr.io/distroless/static-debian12@sha256:')
            and all(DIGEST.fullmatch(image) for image in (images[0], images[-1])),
            'Signals recipe requires pinned Go and distroless images')
    return images[0], images[-1]


def git(repo, *args, token=None):
    environment = dict(os.environ, GIT_TERMINAL_PROMPT='0')
    if token:
        environment.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader',
                           GIT_CONFIG_VALUE_0='Authorization: Bearer '+token)
    result = subprocess.run(['git', '-C', str(repo), *args], env=environment,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    require(result.returncode == 0, f'Git {args[0]} failed with exit {result.returncode}')
    return result.stdout.strip()


class Acceptance:
    def __init__(self, state, key):
        self.state = Path(state).resolve()
        require(local_stack.ROOT not in (self.state, *self.state.parents),
                'acceptance state must be outside the checkout')
        require(bool(KEY.fullmatch(key)), 'acceptance key must be a stable simple identifier')
        self.key = key
        self.base = local_stack.SCOPES['foundry']
        self.project_id = local_stack.project_map('foundry')[PROJECT]
        self.credentials = json.loads((self.state / 'credentials.json').read_text())
        require(self.credentials.get('scope') == 'foundry', 'Foundry installation required')
        self.receipt_path = self.state / 'acceptance' / (key+'.json')
        self.receipt = (json.loads(self.receipt_path.read_text()) if self.receipt_path.exists()
                        else {'schema_version': 1, 'scope': 'foundry', 'project_id': self.project_id,
                              'component': COMPONENT, 'key': key, 'identity': {}, 'stages': [],
                              'end_to_end_verified': False})
        require(self.receipt.get('scope') == 'foundry' and self.receipt.get('key') == key
                and self.receipt.get('project_id') == self.project_id
                and self.receipt.get('component') == COMPONENT, 'receipt scope changed')

    def request(self, method, offset, path, payload=None, token=None, timeout=45, headers=None):
        request_headers = {'Content-Type': 'application/json', **(headers or {})}
        if token:
            request_headers['Authorization'] = 'Bearer '+token
        data = None if payload is None else json.dumps(payload).encode()
        request = urllib.request.Request(f'http://127.0.0.1:{self.base+offset}'+path,
                                         data=data, headers=request_headers, method=method)
        try:
            with urllib.request.build_opener(promoter.NoRedirect).open(request, timeout=timeout) as response:
                body = response.read(2*1024*1024+1)
                require(len(body) <= 2*1024*1024, 'acceptance response exceeds limit')
                return json.loads(body) if body else {}
        except urllib.error.HTTPError as error:
            raise ValueError(f'Foundry stage held: HTTP {error.code}') from None

    def record(self, stage, started, identity):
        entry = {'stage': stage, 'wall_seconds': round(time.monotonic()-started, 3),
                 **safe_identity(identity)}
        self.receipt['stages'].append(entry)
        self.receipt['identity'].update(safe_identity(identity))
        local_stack.write_private(self.receipt_path, self.receipt)
        observation = self.request('POST', 4, '/v1/observations', {
            'project_id': self.project_id,
            'thread_id': identity.get('thread_id') or f'{self.key}-system-thread',
            'brief_id': identity.get('brief_id') or '',
            'run_id': identity.get('run_id') or self.receipt['identity'].get('run_id', ''),
            'kind': 'foundry.acceptance.'+stage,
            'severity': 'high' if stage.endswith('_failed') else 'low',
            'message': json.dumps({'stage': stage, 'wall_seconds': entry['wall_seconds']}),
            'source_ref': 'foundry-acceptance:'+self.key}, self.credentials['signals'],
            headers={'X-Tenant-ID': 'foundry',
                     'Idempotency-Key': hashlib.sha256(json.dumps(entry, sort_keys=True).encode()).hexdigest()})
        entry['signals_observation_id'] = observation['id']
        local_stack.write_private(self.receipt_path, self.receipt)
        return identity

    def verify_seed(self):
        started = time.monotonic()
        repo = self.state / 'repositories' / PROJECT
        require((repo / '.git').is_dir(), 'Foundry system seed repository is missing')
        require(not git(repo, 'status', '--porcelain'), 'Foundry seed has uncommitted changes')
        require(git(repo, 'branch', '--show-current') == 'main', 'Foundry seed must be on main')
        remote = f'http://127.0.0.1:{self.base+5}/foundry/system.git'
        head = git(repo, 'rev-parse', 'HEAD')
        remote_main = git(repo, 'ls-remote', remote, 'refs/heads/main',
                          token=self.credentials['git_operator']).split()[0]
        require(head == remote_main, 'Foundry seed and WALGIT main differ')
        seeded = json.loads((self.state / 'system-seed.json').read_text())
        require(seeded.get('project_id') == self.project_id and seeded.get('seed_commit') == head,
                'Foundry seed receipt does not match the system source')
        pinned_images(repo / 'Dockerfile')
        return self.record('seed_verified', started, {'commit_sha': head,
                           'tree_sha': git(repo, 'rev-parse', 'HEAD^{tree}')})

    def workspace(self):
        started = time.monotonic()
        self.verify_seed()
        remote = 'http://deliver-bridge:8090/git/system'
        script = ('set -eu; if [ -d /workspace/system/.git ]; then '
                  '[ "$(git -C /workspace/system remote get-url origin)" = "'+remote+'" ]; '
                  'else git clone '+remote+' /workspace/system >&2; fi; '
                  'git -C /workspace/system rev-parse HEAD')
        result = subprocess.run(local_stack.compose_command('foundry', self.state) +
                                ['exec', '-T', 'deliver', 'sh', '-c', script],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        require(result.returncode == 0 and bool(SHA.fullmatch(result.stdout.strip())),
                'Foundry workspace clone or Git proxy held')
        require(result.stdout.strip() == self.receipt['identity'].get('commit_sha'),
                'Foundry workspace differs from seeded source')
        return self.record('workspace_ready', started, {'commit_sha': result.stdout.strip()})

    def submission(self):
        return {'tenant_id': 'foundry', 'project_id': self.project_id,
                'thread_id': f'{self.key}-system-thread',
                'brief_id': f'{self.key}-system-brief', 'objective': OBJECTIVE}

    def agent(self, wait_seconds, *, allow_model):
        started = time.monotonic()
        session_id = self.receipt['identity'].get('session_id')
        if not session_id:
            require(allow_model, 'Local Hello agent must quiesce before starting Foundry model work')
            require(any(entry['stage'] == 'workspace_ready' for entry in self.receipt['stages']),
                    'verify Foundry seed and workspace before model work')
            message = ('Invoke submit_run exactly once for the following Foundry system Brief. '
                       'Keep the Signals source repository and durable Run branch. '
                       'Use idempotency_key '+self.key+'-system. '+json.dumps(self.submission()))
            created = self.request('POST', 0, '/eve/v1/session', {'message': message},
                                   self.credentials['human'])
            session_id = created.get('sessionId')
            require(isinstance(session_id, str) and bool(re.fullmatch(r'[A-Za-z0-9._-]{1,128}', session_id)),
                    'Discover did not return a safe session identity')
            self.record('discover_agent_requested', started, {'session_id': session_id})
        deadline = started+wait_seconds
        while True:
            path = '/eve/v1/session/'+session_id+'/stream?startIndex=0&includeTailIndex=1'
            request = urllib.request.Request(f'http://127.0.0.1:{self.base}'+path,
                  headers={'Authorization': 'Bearer '+self.credentials['human']})
            with urllib.request.build_opener(promoter.NoRedirect).open(request, timeout=15) as response:
                body = response.read(2*1024*1024+1)
            require(len(body) <= 2*1024*1024, 'Discover stream exceeds acceptance limit')
            submitted = None
            completed = False
            for line in body.splitlines():
                if not line.strip():
                    continue
                event = json.loads(line)
                if event.get('type') == 'turn.failed':
                    raise ValueError('Foundry Discover turn failed; inspect scoped Signals')
                completed |= event.get('type') == 'turn.completed'
                result = event.get('data', {}).get('result', {})
                if event.get('type') != 'action.result' or event.get('data', {}).get('status') != 'completed' or result.get('toolName') != 'submit_run' or result.get('isError'):
                    continue
                output = result.get('output')
                if isinstance(output, str):
                    try: output = json.loads(output)
                    except json.JSONDecodeError: continue
                while isinstance(output, dict) and isinstance(output.get('run'), dict):
                    output = output['run']
                if isinstance(output, dict) and output.get('run_id') and output.get('branch_ref'):
                    submitted = safe_identity(output)
            if completed:
                require(submitted, 'Discover completed without a confirmed submit_run result')
                return self.record('discover_agent_submitted', started,
                                   {'session_id': session_id, **submitted})
            if time.monotonic() >= deadline:
                raise AwaitingProgress('Foundry Discover turn remains active; retry agent to observe saved session')
            time.sleep(2)

    def run(self):
        run_id = self.receipt['identity'].get('run_id')
        require(run_id, 'real agent must submit the Foundry Run first')
        query = urllib.parse.urlencode({'tenant_id': 'foundry', 'project_id': self.project_id})
        return self.request('GET', 1, '/adam/v1/runs/'+run_id+'?'+query,
                            token=self.credentials['human'])

    def bridge(self, operation, payload=None):
        run_id = self.receipt['identity'].get('run_id')
        require(run_id, 'Foundry Run identity required')
        return self.request('POST', 2,
                f'/v1/projects/{self.project_id}/operations/{operation}',
                {'task': run_id, **(payload or {})}, self.credentials['bridge'][PROJECT], timeout=600)

    def worker_head(self, workspace):
        command = local_stack.compose_command('foundry', self.state) + [
            'exec', '-T', 'deliver', 'git', '-C', workspace, 'rev-parse', 'HEAD^{commit}']
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                text=True)
        head = result.stdout.strip()
        require(result.returncode == 0 and bool(SHA.fullmatch(head)),
                'failed worker Git head could not be verified')
        return head

    def integrated_tree(self, run_id, commit):
        """Read the exact tree of Horde's integrated Run commit, without writes."""
        require(isinstance(run_id, str)
                and bool(re.fullmatch(r'[A-Za-z0-9._-]{1,128}', run_id))
                and bool(SHA.fullmatch(commit)), 'invalid integrated Run identity')
        directory = (f'/data/horde/projects/{self.project_id}/workspaces/'
                     f'{run_id}/integrated')
        command = local_stack.compose_command('foundry', self.state) + [
            'exec', '-T', 'deliver', 'git', '-C', directory,
            'rev-parse', commit+'^{tree}']
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                text=True)
        tree = result.stdout.strip()
        require(result.returncode == 0 and bool(SHA.fullmatch(tree)),
                'could not verify merged Run tree')
        return tree

    def recover(self):
        """Operator-requested recovery of actual edits from this stopped failed Run.

        Horde validates and commits the worker's scoped tree, runs the pinned
        Docker check, and integrates it. This driver never writes that tree.
        """
        started = time.monotonic()
        request = self.receipt.get('recovery_request')
        if request is None:
            inspected = self.bridge('inspect')
            summary = self.bridge('summary')
            run_id = self.receipt['identity'].get('run_id')
            branch_ref = self.receipt['identity'].get('branch_ref')
            require(inspected.get('task', {}).get('status') in ('failed', 'blocked')
                    and summary.get('status') in ('failed', 'blocked'),
                    'Foundry Run must be stopped before failed-step recovery')
            require(not any(attempt.get('state') in ('running', 'uncertain')
                            for attempt in inspected.get('attempts', [])),
                    'active or uncertain attempt prevents failed-step recovery')
            revision_step = self.receipt['identity'].get('revision_step_id')
            allowed_steps = {'implement'}
            if revision_step:
                require(isinstance(revision_step, str)
                        and bool(re.fullmatch(
                            r'feedback-[0-9a-f]{20}|(?:implement|review)\.followup-[0-9a-f]{8}',
                            revision_step)),
                        'saved feedback revision step identity is invalid')
                allowed_steps.add(revision_step)
            elif any(entry['stage'] == 'feedback' for entry in self.receipt['stages']):
                feedback = next(entry for entry in reversed(self.receipt['stages'])
                                if entry['stage'] == 'feedback')
                prior = self.receipt.get('feedback_prior_steps')
                run = self.run()
                item = next((item for item in run.get('feedback', [])
                             if item.get('feedback_id') == self.key+'-system-feedback'), None)
                require(isinstance(prior, list) and run.get('run_id') == run_id
                        and run.get('branch_ref') == branch_ref
                        and item and item.get('target_commit_sha') == feedback['target_commit_sha']
                        and item.get('delivery_state') == 'delivered',
                        'delivered feedback on this Run branch is required for revision recovery')
                native = [item for item in inspected.get('steps', [])
                          if re.fullmatch(r'implement\.followup-[0-9a-f]{8}',
                                          item.get('name') or '')
                          and item.get('name') not in prior]
                require(len(native) == 1 and native[0].get('state') == 'failed',
                        'recovery requires exactly one newly failed implementation followup')
                revision_step = native[0]['name']
                allowed_steps.add(revision_step)
            failed_steps = [item for item in inspected.get('steps', [])
                            if item.get('name') in allowed_steps
                            and item.get('state') == 'failed' and item.get('id')]
            require(len(failed_steps) == 1,
                    'recovery requires one failed agent step in this Run')
            step = failed_steps[0]
            attempts = [item for item in inspected.get('attempts', [])
                        if item.get('step') == step['id'] and item.get('state') == 'failed'
                        and item.get('worker')]
            require(attempts, 'failed implementation has no stopped worker attempt')
            # Horde's inspect contract orders attempts by (started, rowid).
            # Recovery selects the latest by the exact reverse order; UUID
            # lexical order is unrelated when attempts share one timestamp.
            attempt = attempts[-1]
            worker = next((item for item in inspected.get('workers', [])
                           if item.get('id') == attempt['worker']), None)
            require(worker and isinstance(worker.get('workspace'), str),
                    'failed worker workspace is unavailable')
            require(bool(re.fullmatch(r'[A-Za-z0-9-]{1,128}', attempt['worker']))
                    and worker['workspace'] == (
                        f'/workspace/.horde-workspaces/{self.project_id}/{run_id}/{attempt["worker"]}'),
                    'failed worker is outside the scoped Foundry workspace')
            worker_head = self.worker_head(worker['workspace'])
            branch = summary.get('run') or {}
            run_head = branch.get('head_commit_sha')
            require(branch.get('branch_ref') == branch_ref
                    and bool(SHA.fullmatch(worker_head)) and bool(SHA.fullmatch(run_head or '')),
                    'failed worker and Run branch identities are incomplete')
            request = {'step': step['name'], 'expected_worker_head': worker_head,
                       'expected_run_head': run_head,
                       'validation': ['docker', 'build', '--target', 'checks', '.'],
                       'idempotency_key': f'{self.key}-system-recover-{step["name"]}-{attempt["id"]}'}
            self.receipt['recovery_request'] = request
            local_stack.write_private(self.receipt_path, self.receipt)
        response = self.bridge('run_recover_step', request)
        require(response.get('recovered') is True
                and response.get('task') == self.receipt['identity'].get('run_id')
                and response.get('step') == request['step']
                and response.get('idempotency_key') == request['idempotency_key']
                and response.get('validation') == request['validation']
                and response.get('branch_ref') == self.receipt['identity'].get('branch_ref')
                and bool(SHA.fullmatch(response.get('worker_commit_sha') or ''))
                and bool(SHA.fullmatch(response.get('run_head_sha') or ''))
                and bool(SHA.fullmatch(response.get('tree_sha') or ''))
                and response['worker_commit_sha'] != request['expected_worker_head']
                and response['worker_commit_sha'] != response['run_head_sha']
                and response['run_head_sha'] != request['expected_run_head'],
                'recovery did not advance the same verified Run branch')
        require(self.integrated_tree(response['task'], response['run_head_sha']) == response['tree_sha'],
                'recovered Run tree differs from the merged Run tree')
        repeated = self.bridge('run_recover_step', request)
        require(repeated == response, 'recovery replay changed its committed identity')
        self.record('agent_change_recovered', started,
                    {'head_sha': response['run_head_sha'], 'tree_sha': response['tree_sha'],
                     'branch_ref': response['branch_ref'],
                     'run_id': response['task'],
                     **({'revision_step_id': response['step']}
                        if response['step'] != 'implement' else {})})
        # Keep the pinned request through a lost response and replay. Once its
        # result is durable, a later failed revision must select a new attempt.
        self.receipt.pop('recovery_request', None)
        local_stack.write_private(self.receipt_path, self.receipt)
        return response

    def wait(self, wait_seconds):
        started = time.monotonic(); deadline = started+wait_seconds
        first = self.receipt['identity'].get('commit_sha')
        feedback = next((entry.get('target_commit_sha') for entry in reversed(self.receipt['stages'])
                         if entry['stage'] == 'feedback'), None)
        while True:
            summary = self.bridge('summary')
            branch = summary.get('run') or {}
            head = branch.get('head_commit_sha')
            require(not branch.get('branch_ref') or branch['branch_ref'] == self.receipt['identity'].get('branch_ref'),
                    'worker switched away from the durable Run branch')
            if summary.get('status') == 'succeeded' and head:
                if head not in (first, feedback):
                    return self.record('feedback_revision_committed' if feedback else 'agent_change_committed',
                                       started, branch)
                if head == first and not feedback:
                    raise ValueError('worker finished without a changed committed branch')
            if summary.get('status') in ('failed', 'cancelled'):
                raise ValueError('Foundry worker is held; repair and resume the same Run')
            if time.monotonic() >= deadline:
                raise AwaitingProgress('Foundry worker has not committed the required revision')
            time.sleep(5)

    def integrate(self):
        started = time.monotonic()
        main = self.bridge('run_main_head')
        summary = self.bridge('summary')
        branch = summary.get('run') or {}
        head = branch.get('head_commit_sha') or branch.get('head_sha')
        require(head and bool(SHA.fullmatch(head)), 'Delivery summary has no branch head')
        response = self.bridge('run_integrate_main',
                    {'expected_head': head, 'expected_main_head': main['expected_main_head']})
        return self.record('integrated', started, response)

    def publish(self):
        started = time.monotonic()
        identity = self.receipt['identity']
        repo = self.state / 'repositories' / PROJECT
        builder, runtime = pinned_images(repo / 'Dockerfile')
        request = {'scope': 'foundry', 'project_id': self.project_id,
                   'project_slug': PROJECT, 'component': COMPONENT,
                   'run_id': identity.get('run_id'), 'built_commit': identity.get('head_sha'),
                   'tree_sha': identity.get('tree_sha'), 'builder_image': builder,
                   'runtime_image': runtime}
        require(all(request.values()), 'publication requires integrated Run and pinned recipe')
        script = (local_stack.ROOT / 'examples/local-projects/publish_inside.py').read_text()
        command = (local_stack.compose_command('foundry', self.state) +
                   ['exec', '-T', 'deliver', 'python3', '-c', script])
        log_path = self.state / 'acceptance' / (self.key+'-publisher.log')
        log_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        with log_path.open('ab') as log:
            probe = subprocess.run(command, input=json.dumps({**request, 'mode': 'probe'}),
                                   text=True, stdout=subprocess.PIPE, stderr=log)
            require(probe.returncode == 0, 'Foundry artifact reuse probe failed')
            reused = json.loads(probe.stdout).get('reused')
            require(type(reused) is bool, 'Foundry artifact reuse probe returned invalid state')
            if not reused:
                admission = local_stack.artifact_admission('foundry', self.state)
                require(admission['admitted'], 'Foundry registry publication paused at artifact threshold')
                request['registry_admission'] = {'scope': 'foundry', 'admitted': True,
                                                 'checked_at': time.time()}
            result = subprocess.run(command, input=json.dumps(request), text=True,
                                    stdout=subprocess.PIPE, stderr=log)
        require(result.returncode == 0, 'Foundry sandbox publication failed; inspect private build log')
        build = json.loads(result.stdout)
        require(build.get('run_id') == request['run_id'] and build.get('component') == COMPONENT
                and build.get('built_commit') == request['built_commit']
                and build.get('tree_sha') == request['tree_sha']
                and build.get('platform') == 'linux/arm64', 'publisher changed source identity')
        path = self.state / 'acceptance' / f'{self.key}-signals-build-{build["built_commit"]}.json'
        local_stack.write_private(path, build)
        self.receipt['build_receipt'] = str(path)
        self.record('built', started, {'commit_sha': build['built_commit'],
                    'tree_sha': build['tree_sha'], 'artifact_digest': build['image']})
        return path

    def checkpoint(self, build_receipt):
        started = time.monotonic()
        build = json.loads(Path(build_receipt).read_text())
        identity = self.receipt['identity']
        head = identity.get('head_sha') or identity.get('head_commit_sha')
        require(build.get('schema_version') == 1 and build.get('scope') == 'foundry'
                and build.get('project_id') == self.project_id
                and build.get('project_slug') == PROJECT
                and build.get('component') == COMPONENT
                and build.get('run_id') == identity.get('run_id'),
                'build receipt belongs to another component or Run')
        require(head and build.get('built_commit') == head
                and build.get('tree_sha') == identity.get('tree_sha'),
                'build receipt differs from the integrated Run checkpoint')
        require(build.get('platform') == 'linux/arm64' and bool(DIGEST.fullmatch(build.get('image', '')))
                and build['image'].startswith('registry:5000/foundry/system@sha256:'),
                'component artifact must be the immutable Foundry system image')
        response = self.bridge('run_checkpoint', {
            'expected_head': head, 'expected_main_head': identity['expected_main_head'],
            'artifact_digest': build['image'], 'build_id': f'{self.key}-system-{head}',
            'validation': ['docker', 'build', '--target', 'checks', '.'],
            'idempotency_key': f'{self.key}-checkpoint-{head}'})
        self.bridge('run_publish', {'expected_head': head})
        return self.record('checkpoint', started, {'commit_sha': head,
                           'artifact_digest': build['image'],
                           'validation_id': response.get('validation_id')})

    def verify_health(self, endpoint, *, revised):
        url = urllib.parse.urlsplit(endpoint)
        require(url.scheme == 'http' and url.hostname in ('127.0.0.1', 'localhost')
                and url.port in (17320, 17330) and not url.username and not url.password,
                'Signals endpoint must be the scoped Foundry loopback port')
        request = urllib.request.Request(endpoint.rstrip('/')+'/healthz')
        with urllib.request.build_opener(promoter.NoRedirect).open(request, timeout=10) as response:
            body = response.read(65537)
            require(response.status == 200 and len(body) <= 65536, 'Signals health request failed')
        health = json.loads(body)
        require(health.get('status') == 'ok' and health.get('service') == 'signals',
                'Signals health lacks the first agent change')
        if revised:
            require(health.get('contract') == 'foundry-v1',
                    'Signals health lacks the feedback revision')
        return health

    def ready_preview(self, wait_seconds):
        deadline = time.monotonic()+wait_seconds
        while True:
            run = self.run(); preview = run.get('preview') or {}
            head = run.get('head_commit_sha')
            if (preview and not preview.get('stale') and head
                    and preview.get('commit_sha') == head == run.get('validated_sha')
                    and preview.get('artifact_digest') == self.receipt['identity'].get('artifact_digest')):
                self.verify_health(preview['url'], revised=any(x['stage'] == 'feedback' for x in self.receipt['stages']))
                return run, preview
            if time.monotonic() >= deadline:
                raise AwaitingProgress('Foundry verified preview is not ready')
            time.sleep(2)

    def preview(self, wait_seconds):
        started = time.monotonic()
        run, preview = self.ready_preview(wait_seconds)
        return self.record('preview_verified', started,
                           {'run_id': run['run_id'], **safe_identity(preview)})

    def feedback(self, wait_seconds):
        started = time.monotonic()
        require(not any(entry['stage'] == 'feedback' for entry in self.receipt['stages']),
                'Foundry feedback has already been delivered for this Run')
        run, preview = self.ready_preview(wait_seconds)
        if 'feedback_prior_steps' not in self.receipt:
            inspected = self.bridge('inspect')
            prior = [step.get('name') for step in inspected.get('steps', [])]
            require(len(prior) <= 200 and all(isinstance(name, str)
                    and bool(re.fullmatch(r'[A-Za-z0-9._-]{1,128}', name)) for name in prior),
                    'prior workflow step identities are invalid')
            self.receipt['feedback_prior_steps'] = prior
            local_stack.write_private(self.receipt_path, self.receipt)
        payload = {'tenant_id': 'foundry', 'project_id': self.project_id,
                   'feedback_id': self.key+'-system-feedback',
                   'idempotency_key': self.key+'-system-feedback',
                   'target_commit_sha': preview['commit_sha'], 'body': FEEDBACK,
                   'path': 'internal/signals/server.go', 'line': None}
        response = self.request('POST', 1, '/adam/v1/runs/'+run['run_id']+'/feedback',
                                payload, self.credentials['human'])
        return self.record('feedback', started,
                    {**safe_identity(response), 'target_commit_sha': preview['commit_sha']})

    def continue_feedback(self, wait_seconds=30):
        """Schedule exactly one revision agent in the existing Run after feedback.

        The deterministic workflow step name is the retry identity. If the
        bridge response is lost, reading back the exact step/spec reconciles it.
        """
        started = time.monotonic()
        feedback = next((entry for entry in reversed(self.receipt['stages'])
                         if entry['stage'] == 'feedback'), None)
        require(feedback and bool(SHA.fullmatch(feedback.get('target_commit_sha') or '')),
                'verified branch feedback required before scheduling revision')
        run = self.run()
        branch_ref = self.receipt['identity'].get('branch_ref')
        require(run.get('run_id') == self.receipt['identity'].get('run_id')
                and run.get('branch_ref') == branch_ref,
                'feedback no longer belongs to this durable Run branch')
        feedback_id = self.key+'-system-feedback'
        item = next((item for item in run.get('feedback', [])
                     if item.get('feedback_id') == feedback_id), None)
        require(item and item.get('target_commit_sha') == feedback['target_commit_sha']
                and item.get('delivery_state') == 'delivered',
                'feedback must be delivered against the reviewed commit')
        prior_steps = self.receipt.get('feedback_prior_steps')
        require(isinstance(prior_steps, list),
                'workflow baseline must be recorded before feedback delivery')
        step_id = 'feedback-'+hashlib.sha256(
            (feedback_id+'\0'+feedback['target_commit_sha']).encode()).hexdigest()[:20]
        spec = {'id': step_id, 'kind': 'agent', 'role': 'worker', 'needs': ['review'],
                'scope': ['internal/signals/server.go', 'internal/signals/server_test.go'],
                'tools': ['read_file', 'search', 'write_file', 'apply_patch', 'command'],
                'instructions': (FEEDBACK+' The feedback targets exact commit '+
                                 feedback['target_commit_sha']+'. Continue this existing Run '+
                                 'branch; do not submit another Run or create a PR.'),
                'acceptance': ['Go regression test covers status, service, and contract',
                               'Docker checks target passes',
                               'revision committed on the same Run branch'],
                'attempts': 1}

        def readback():
            inspected = self.bridge('inspect')
            existing = next((step for step in inspected.get('steps', [])
                             if step.get('name') == step_id), None)
            if existing:
                observed = existing.get('spec')
                observed = json.loads(observed) if isinstance(observed, str) else observed
                require(isinstance(observed, dict)
                        and all(observed.get(key) == value for key, value in spec.items()),
                        'feedback revision step ID is bound to another workflow spec')
            native = [step for step in inspected.get('steps', [])
                      if isinstance(step.get('name'), str)
                      and re.fullmatch(r'[A-Za-z0-9._-]+\.followup-[0-9a-f]{8}',
                                       step['name'])
                      and step['name'] not in prior_steps]
            require(len(native) <= 1, 'multiple native feedback workers require reconciliation')
            require(not (existing and native),
                    'both explicit and native feedback workers require reconciliation')
            require(not native or bool(re.fullmatch(
                    r'(?:implement|review)\.followup-[0-9a-f]{8}', native[0]['name'])),
                    'unrelated native followup needs reconciliation before revision')
            notified = any(worker.get('status') == 'notified'
                           for worker in inspected.get('workers', []))
            return existing, (native[0] if native else None), notified

        deadline = time.monotonic()+wait_seconds
        while True:
            existing, native, notified = readback()
            if native:
                return self.record('feedback_revision_scheduled', started,
                        {'run_id': run['run_id'], 'branch_ref': branch_ref,
                         'target_commit_sha': feedback['target_commit_sha'],
                         'revision_step_id': native['name'], 'revision_source': 'horde_wake'})
            if existing:
                break
            if not notified:
                break
            if time.monotonic() >= deadline:
                raise AwaitingProgress('notified Horde worker is scheduling feedback revision')
            time.sleep(2)

        if not existing:
            summary = self.bridge('summary')
            review = next((step for step in summary.get('steps', [])
                           if step.get('name') == 'review'), None)
            require(summary.get('status') == 'succeeded'
                    and (summary.get('run') or {}).get('branch_ref') == branch_ref
                    and (summary.get('run') or {}).get('head_commit_sha') == feedback['target_commit_sha']
                    and run.get('head_commit_sha') == feedback['target_commit_sha']
                    and review and review.get('state') == 'succeeded',
                    'Run must complete review at the feedback commit before revision starts')
            try:
                self.bridge('add_steps', {'steps': [spec]})
            except (ValueError, OSError, urllib.error.URLError):
                # A lost response can follow a committed workflow revision.
                if not readback()[0]:
                    raise
            require(readback()[0], 'feedback revision was not recorded on this Run')
        return self.record('feedback_revision_scheduled', started,
                           {'run_id': run['run_id'], 'branch_ref': branch_ref,
                            'target_commit_sha': feedback['target_commit_sha'],
                            'revision_step_id': step_id, 'revision_source': 'explicit_step'})

    def release(self, wait_seconds):
        started = time.monotonic()
        require(any(entry['stage'] == 'feedback_revision_committed' for entry in self.receipt['stages']),
                'feedback-driven revision must commit before Foundry release')
        run, preview = self.ready_preview(wait_seconds)
        require(run.get('validation_id') and run.get('validated_sha'),
                'Foundry Run lacks signed checkpoint identity')
        self.verify_health(preview['url'], revised=True)
        acceptance_key = (self.key+'-system-accept-'+
                          hashlib.sha256(preview['preview_id'].encode()).hexdigest()[:16])
        path = '/adam/v1/runs/'+run['run_id']
        self.request('POST', 1, path+'/accept', {
            'tenant_id': 'foundry', 'project_id': self.project_id,
            'idempotency_key': acceptance_key, 'commit_sha': run['validated_sha'],
            'validation_id': run['validation_id'], 'preview_id': preview['preview_id'],
            'artifact_digest': preview['artifact_digest']}, self.credentials['human'])
        release_key = f'{self.key}-system-release-{run["validated_sha"]}'
        payload = {'tenant_id': 'foundry', 'project_id': self.project_id,
                   'acceptance_idempotency_key': acceptance_key,
                   'idempotency_key': release_key,
                   'expected_main_head': self.receipt['identity']['expected_main_head']}
        response = self.request('POST', 1, path+'/promote', payload,
                                self.credentials['human'], timeout=600)
        if response.get('state') != 'succeeded':
            self.record('promotion_held', started, response)
            raise ValueError('Foundry release is not verified')
        identity = self.receipt['identity']
        require(response.get('validated_tree_sha') == identity.get('tree_sha')
                and response.get('commit_sha') == run['validated_sha']
                and response.get('artifact_digest') == preview['artifact_digest']
                and response.get('merge_commit_sha') != response.get('commit_sha')
                and bool(SHA.fullmatch(response.get('merge_commit_sha') or '')),
                'Foundry release differs from reviewed artifact or tree')
        self.verify_health(f'http://127.0.0.1:{self.base+20}', revised=True)
        repeated = self.request('POST', 1, path+'/promote', payload,
                                self.credentials['human'], timeout=600)
        require(safe_identity(repeated) == safe_identity(response),
                'Foundry promotion replay changed verified identity')
        self.record('released', started, response)
        self.receipt['release_key'] = release_key
        local_stack.write_private(self.receipt_path, self.receipt)
        return response

    def promote(self, local_state):
        started = time.monotonic()
        release_key = self.receipt.get('release_key')
        build_path = Path(self.receipt.get('build_receipt', ''))
        require(release_key and build_path.is_file(), 'accepted Foundry release and original build receipt required')
        build = json.loads(build_path.read_text())
        require(build.get('image', '').startswith('registry:5000/foundry/system@sha256:'),
                'Foundry build receipt names another source')
        external = {**build, 'image': build['image'].replace('registry:5000/',
                                                            '127.0.0.1:17350/', 1)}
        release = promoter.fetch_release(self.state, release_key)
        require(release.get('idempotency_key') == release_key,
                'Foundry release identity changed')
        promoter.validate_association(COMPONENT, release, external)
        local_state = Path(local_state).resolve()
        expected = self.receipt.get('local_manifest_hash')
        if not expected:
            expected = promoter.manifest_hash(json.loads((local_state/'images.json').read_text()))
            self.receipt['local_manifest_hash'] = expected
            local_stack.write_private(self.receipt_path, self.receipt)
        result = promoter.promote(self.state, local_state, COMPONENT, release_key,
                                  external, expected, self.key+'-system-local-promotion')
        if result.get('state') != 'succeeded':
            self.record('local_promotion_held', started, {})
            raise ValueError('Foundry component promotion to Local remains retryable')
        self.record('local_component_promoted', started, {
            'run_id': release['run_id'], 'commit_sha': release['commit_sha'],
            'tree_sha': release['validated_tree_sha'],
            'merge_commit_sha': release['merge_commit_sha'],
            'artifact_digest': result['image']})
        self.receipt['component_promotion_verified'] = True
        # End to end certification also requires Local's three-project suite
        # after this component pin changes. That evidence is owned separately.
        local_stack.write_private(self.receipt_path, self.receipt)
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=('workspace', 'agent', 'wait', 'recover', 'integrate',
                        'publish', 'checkpoint', 'preview', 'feedback', 'continue-feedback', 'release',
                        'promote', 'status'))
    parser.add_argument('--state-dir', type=Path, required=True)
    parser.add_argument('--key', required=True)
    parser.add_argument('--local-state', type=Path)
    parser.add_argument('--build-receipt', type=Path)
    parser.add_argument('--allow-model', action='store_true',
                        help='Operator confirms Local Hello agent has quiesced')
    parser.add_argument('--wait-seconds', type=int, default=60)
    args = parser.parse_args()
    driver = Acceptance(args.state_dir, args.key)
    started = time.monotonic()
    try:
        if args.operation == 'agent': driver.agent(args.wait_seconds, allow_model=args.allow_model)
        elif args.operation == 'wait': driver.wait(args.wait_seconds)
        elif args.operation == 'checkpoint':
            require(args.build_receipt, 'checkpoint requires original published build receipt')
            driver.checkpoint(args.build_receipt)
        elif args.operation == 'preview': driver.preview(args.wait_seconds)
        elif args.operation == 'feedback': driver.feedback(args.wait_seconds)
        elif args.operation == 'continue-feedback': driver.continue_feedback(args.wait_seconds)
        elif args.operation == 'release': driver.release(args.wait_seconds)
        elif args.operation == 'promote':
            require(args.local_state, 'Local state is required for component promotion')
            driver.promote(args.local_state)
        elif args.operation == 'status':
            driver.record('observed', started, driver.run())
        else: getattr(driver, args.operation)()
    except AwaitingProgress:
        driver.record(args.operation+'_pending', started,
                      {'run_id': driver.receipt['identity'].get('run_id')})
        print(json.dumps({'receipt': str(driver.receipt_path), 'pending': True,
                          'end_to_end_verified': False}))
        return
    except (ValueError, OSError, KeyError, urllib.error.URLError):
        driver.record(args.operation+'_failed', started,
                      {'run_id': driver.receipt['identity'].get('run_id')})
        raise
    print(json.dumps({'receipt': str(driver.receipt_path),
                      'end_to_end_verified': driver.receipt['end_to_end_verified']}))


if __name__ == '__main__':
    try: main()
    except (ValueError, OSError, KeyError, urllib.error.URLError) as error:
        if isinstance(error, ValueError): raise SystemExit(str(error)) from None
        raise SystemExit('Foundry acceptance held; inspect private stage status and retry safely') from None
