#!/usr/bin/env python3
"""Explicit, resumable acceptance stages for Local's three example projects.

Build publication is a separate command. This driver never forges checkpoint or
acceptance proofs and never uses a GitHub PR or workflow for example projects.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

import local_stack

PROJECTS = ('hello', 'calculator', 'notes')
OBJECTIVES = {
    'hello': 'Change the homepage greeting to Hello from our branch. Update meaningful tests, run cargo test --locked, and commit the change on this Run branch. Keep /healthz and /identity working.',
    'calculator': 'Add subtraction to /calculate using operation=subtract while preserving default addition. Update the form and add meaningful tests. Run cargo test --locked and commit on this Run branch. Keep health and identity working.',
    'notes': 'Show the number of stored notes on the Notes page. Add a meaningful persistence/count test, preserve escaped content, run cargo test --locked, and commit on this Run branch.',
}
FEEDBACK = {
    'hello': 'Revise the greeting to Hello from our reviewed branch. Update its test, verify cargo test --locked, and commit the revision on the same Run branch.',
    'calculator': 'Please make an unknown operation return HTTP 400 rather than silently using addition. Add a regression test, run cargo test --locked, and commit on the same branch.',
    'notes': 'Please display singular 1 note and plural 2 notes correctly. Cover zero, one, and multiple notes, run cargo test --locked, and commit on this same branch.',
}
SHA = re.compile(r'[0-9a-f]{40}|[0-9a-f]{64}')
DIGEST = re.compile(r'[^@\s]+@sha256:[0-9a-f]{64}')
SAFE_FIELDS = ('intent_id', 'run_id', 'thread_id', 'brief_id', 'branch_ref', 'state',
               'commit_sha', 'head_commit_sha', 'head_sha', 'tree_sha', 'validation_id',
               'expected_main_head', 'merge_commit_sha', 'validated_tree_sha', 'artifact_digest',
               'preview_id', 'url', 'idempotency_key', 'session_id', 'target_commit_sha',
               'revision_step_id', 'revision_source')
RECOVERY_FIELDS = ('worker_commit_sha', 'run_head_sha')


class AwaitingProgress(ValueError):
    """A bounded observation ended while durable work continues."""


def safe_identity(value):
    if not isinstance(value, dict):
        raise ValueError('expected an object response')
    return {key: value[key] for key in (*SAFE_FIELDS, *RECOVERY_FIELDS) if key in value}


def validate_key(value):
    if not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9._-]{0,31}', value):
        raise ValueError('acceptance key must be a simple stable identifier')
    return value


def git(repo, *arguments, token=None):
    environment = dict(os.environ, GIT_TERMINAL_PROMPT='0')
    if token:
        environment.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader',
                           GIT_CONFIG_VALUE_0='Authorization: Bearer '+token)
    result = subprocess.run(['git', '-C', str(repo), *arguments], env=environment,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if result.returncode:
        # Git diagnostics can include upstream response bodies; keep them private.
        raise ValueError(f'Git {arguments[0]} failed with exit {result.returncode}')
    return result.stdout.strip()


def seed_repository(destination, source, dockerfile):
    if destination.exists():
        if not (destination / '.git').is_dir():
            raise ValueError('existing seed directory is not a Git repository')
        if git(destination, 'status', '--porcelain'):
            raise ValueError('existing seed has uncommitted work; refusing to replace it')
        return git(destination, 'rev-parse', 'HEAD')
    destination.mkdir(parents=True, mode=0o700)
    for path in source.rglob('*'):
        if path.is_symlink():
            raise ValueError('seed cannot contain symbolic links')
        if 'target' in path.relative_to(source).parts or '.git' in path.relative_to(source).parts:
            continue
        if path.is_file():
            output = destination / path.relative_to(source)
            output.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, output)
    shutil.copyfile(dockerfile, destination / 'Dockerfile')
    git(destination, 'init', '-b', 'main')
    git(destination, 'config', 'user.name', 'Local acceptance')
    git(destination, 'config', 'user.email', 'local-acceptance@horde.invalid')
    git(destination, 'config', 'commit.gpgsign', 'false')
    git(destination, 'add', '.')
    git(destination, 'commit', '-m', 'feat: seed independently deployable example')
    return git(destination, 'rev-parse', 'HEAD')


class Acceptance:
    def __init__(self, state, key):
        self.state = Path(state).resolve()
        if local_stack.ROOT == self.state or local_stack.ROOT in self.state.parents:
            raise ValueError('acceptance state must be outside the checkout')
        self.credentials = json.loads((self.state / 'credentials.json').read_text())
        if self.credentials.get('scope') != 'local':
            raise ValueError('example acceptance requires the Local installation')
        self.key = validate_key(key)
        self.base = local_stack.SCOPES['local']
        self.receipt_path = self.state / 'acceptance' / (self.key+'.json')
        if self.receipt_path.exists():
            self.receipt = json.loads(self.receipt_path.read_text())
            if self.receipt.get('key') != key:
                raise ValueError('receipt key mismatch')
        else:
            self.receipt = {'schema_version': 1, 'scope': 'local', 'key': key,
                            'projects': {}, 'stages': [], 'end_to_end_verified': False}

    def request(self, method, offset, path, payload=None, token=None, timeout=45, extra_headers=None):
        headers = {'Content-Type': 'application/json'}
        if token:
            headers['Authorization'] = 'Bearer '+token
        headers.update(extra_headers or {})
        body = None if payload is None else json.dumps(payload).encode()
        message = urllib.request.Request(f'http://127.0.0.1:{self.base+offset}'+path,
                                         data=body, headers=headers, method=method)
        try:
            with urllib.request.urlopen(message, timeout=timeout) as response:
                data = response.read(2*1024*1024+1)
                if len(data) > 2*1024*1024:
                    raise ValueError('response exceeds acceptance limit')
                return json.loads(data) if data else {}
        except urllib.error.HTTPError as error:
            raise ValueError(f'HTTP stage held: status {error.code}') from None

    def record(self, project, stage, started, identity):
        entry = {'project_id': self.project_id(project), 'stage': stage,
                 'wall_seconds': round(time.monotonic()-started, 3), **safe_identity(identity)}
        self.receipt['stages'].append(entry)
        self.receipt['projects'].setdefault(project, {}).update(safe_identity(identity))
        local_stack.write_private(self.receipt_path, self.receipt)
        telemetry_key = hashlib.sha256(json.dumps(entry, sort_keys=True).encode()).hexdigest()
        response = self.request('POST', 4, '/v1/observations', {
            'project_id': self.project_id(project), 'thread_id': identity.get('thread_id') or f'{self.key}-{project}-thread',
            'brief_id': identity.get('brief_id') or '', 'run_id': identity.get('run_id') or '',
            'kind': 'local.acceptance.'+stage, 'severity': 'high' if stage.endswith('_failed') else 'low',
            'message': json.dumps({'stage': stage, 'wall_seconds': entry['wall_seconds']}),
            'source_ref': 'local-acceptance:'+self.key+':'+project}, self.credentials['signals'],
            extra_headers={'X-Tenant-ID': 'local', 'Idempotency-Key': telemetry_key})
        entry['signals_observation_id'] = response['id']
        local_stack.write_private(self.receipt_path, self.receipt)
        return identity

    def seed(self, project):
        started = time.monotonic()
        source = local_stack.ROOT / 'examples/local-projects' / project
        destination = self.state / 'repositories' / project
        commit = seed_repository(destination, source, source.parent / 'build.Dockerfile')
        remote = f'http://127.0.0.1:{self.base+5}/local/{project}.git'
        if not git(destination, 'remote'):
            git(destination, 'remote', 'add', 'origin', remote)
        if git(destination, 'remote', 'get-url', 'origin') != remote:
            raise ValueError('seed remote differs from this Local installation')
        git(destination, 'push', 'origin', 'main', token=self.credentials['git_operator'])
        return self.record(project, 'seed', started, {'commit_sha': commit,
                           'tree_sha': git(destination, 'rev-parse', commit+'^{tree}')})

    def workspace(self, project):
        started = time.monotonic()
        remote = 'http://deliver-bridge:8090/git/'+project
        directory = '/workspace/'+project
        script = ('set -eu; if [ -d '+directory+'/.git ]; then '
                  '[ "$(git -C '+directory+' remote get-url origin)" = "'+remote+'" ]; '
                  'else git clone '+remote+' '+directory+' >&2; fi; '
                  'git -C '+directory+' rev-parse HEAD')
        result = subprocess.run(local_stack.compose_command('local', self.state) +
                    ['exec', '-T', 'deliver', 'sh', '-c', script],
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if result.returncode:
            raise ValueError('workspace clone held; verify scoped Git helper and proxy authentication')
        head = result.stdout.strip()
        if not SHA.fullmatch(head):
            raise ValueError('workspace did not report a valid commit identity')
        return self.record(project, 'workspace_ready', started, {'commit_sha': head})

    def project_id(self, project):
        mapping = local_stack.project_map('local')
        return mapping[project]

    def submission(self, project):
        return {'tenant_id': 'local', 'project_id': self.project_id(project),
                'thread_id': f'{self.key}-{project}-thread',
                'brief_id': f'{self.key}-{project}-brief', 'objective': OBJECTIVES[project]}

    def submit(self, project):
        started = time.monotonic()
        payload = self.submission(project)
        keys = self.receipt.setdefault('submission_keys', {})
        key = keys.setdefault(project, f'{self.key}-{project}-direct-v1')
        local_stack.write_private(self.receipt_path, self.receipt)
        path = '/adam/v1/run-submissions/'+key
        response = self.request('POST', 1, path, payload, self.credentials['human'])
        repeated = self.request('POST', 1, path, payload, self.credentials['human'])
        response = response.get('run', response)
        repeated = repeated.get('run', repeated)
        if (response.get('run_id'), response.get('branch_ref')) != (repeated.get('run_id'), repeated.get('branch_ref')):
            raise ValueError('submission replay changed the Run identity')
        return self.record(project, 'submitted', started, response)

    def run(self, project):
        run_id = self.receipt['projects'].get(project, {}).get('run_id')
        if not run_id:
            raise ValueError('submit the Run first')
        query = urllib.parse.urlencode({'tenant_id': 'local', 'project_id': self.project_id(project)})
        return self.request('GET', 1, '/adam/v1/runs/'+run_id+'?'+query, token=self.credentials['human'])

    def bridge(self, project, operation, payload):
        run_id = self.receipt['projects'].get(project, {}).get('run_id')
        if not run_id:
            raise ValueError('submit the Run first')
        return self.request('POST', 2, f'/v1/projects/{self.project_id(project)}/operations/{operation}',
                            {'task': run_id, **payload}, self.credentials['bridge'][project], timeout=600)

    def agent(self, project, wait_seconds):
        started = time.monotonic()
        prior = self.receipt['projects'].get(project, {})
        session_id = prior.get('session_id')
        if not session_id:
            payload = self.submission(project)
            message = ('Please invoke submit_run exactly once with this project Brief. '
                       'Do not choose another project or repository. Use idempotency_key '+
                       self.key+'-'+project+'. '+json.dumps(payload))
            created = self.request('POST', 0, '/eve/v1/session', {'message': message},
                                   self.credentials['human'])
            session_id = created.get('sessionId')
            if not session_id or not re.fullmatch(r'[A-Za-z0-9._-]+', session_id):
                raise ValueError('Discover did not return a safe session identity')
            self.record(project, 'discover_agent_requested', started, {'session_id': session_id})
        deadline = started+wait_seconds
        while True:
            path = '/eve/v1/session/'+session_id+'/stream?startIndex=0&includeTailIndex=1'
            request = urllib.request.Request(f'http://127.0.0.1:{self.base}'+path,
                    headers={'Authorization': 'Bearer '+self.credentials['human']})
            with urllib.request.urlopen(request, timeout=15) as response:
                body = response.read(2*1024*1024+1)
            if len(body) > 2*1024*1024:
                raise ValueError('Discover stream exceeds bounded acceptance limit')
            events = [json.loads(line) for line in body.splitlines() if line.strip()]
            submitted = None
            completed = False
            for event in events:
                if event.get('type') == 'turn.failed':
                    raise ValueError('Discover agent turn failed; inspect scoped Signals')
                completed |= event.get('type') == 'turn.completed'
                if event.get('type') != 'action.result' or event.get('data', {}).get('status') != 'completed':
                    continue
                result = event.get('data', {}).get('result', {})
                if result.get('toolName') == 'submit_run' and not result.get('isError'):
                    output = result.get('output')
                    if isinstance(output, str):
                        try:
                            output = json.loads(output)
                        except json.JSONDecodeError:
                            continue
                    while isinstance(output, dict) and isinstance(output.get('run'), dict):
                        output = output['run']
                    if isinstance(output, dict) and output.get('run_id') and output.get('branch_ref'):
                        submitted = safe_identity(output)
            if completed:
                if not submitted:
                    raise ValueError('Discover completed without confirmed submit_run output')
                return self.record(project, 'discover_agent_submitted', started,
                                   {'session_id': session_id, **submitted})
            if time.monotonic() >= deadline:
                raise AwaitingProgress('Discover turn is still pending; repeat agent to observe its saved session')
            time.sleep(2)

    def feedback(self, project, wait_seconds=60):
        started = time.monotonic()
        run, preview = self.ready_preview(project, wait_seconds)
        baseline = self.receipt.setdefault('feedback_baselines', {}).get(project)
        if not baseline:
            summary = self.bridge(project, 'summary', {})
            baseline = {'target_commit_sha': preview['commit_sha'],
                        'agent_steps': [step['name'] for step in summary.get('steps', [])
                                        if step.get('kind') == 'agent' and isinstance(step.get('name'), str)]}
            self.receipt['feedback_baselines'][project] = baseline
            local_stack.write_private(self.receipt_path, self.receipt)
        if baseline['target_commit_sha'] != preview['commit_sha']:
            raise ValueError('feedback baseline differs from the reviewed preview')
        payload = {'tenant_id': 'local', 'project_id': self.project_id(project),
                   'feedback_id': f'{self.key}-{project}-feedback',
                   'idempotency_key': f'{self.key}-{project}-feedback',
                   'target_commit_sha': preview['commit_sha'], 'body': FEEDBACK[project],
                   'path': None, 'line': None}
        response = self.request('POST', 1, '/adam/v1/runs/'+run['run_id']+'/feedback',
                                payload, self.credentials['human'])
        return self.record(project, 'feedback', started, {**safe_identity(response), 'target_commit_sha': preview['commit_sha']})

    def continue_feedback(self, project, wait_seconds=30):
        """Observe native wake first; append one same-Run agent step if needed."""
        started = time.monotonic()
        prior = self.receipt['projects'].get(project, {})
        run_id, branch = prior.get('run_id'), prior.get('branch_ref')
        baseline = self.receipt.get('feedback_baselines', {}).get(project)
        target = baseline.get('target_commit_sha') if baseline else None
        if not run_id or not branch or not target:
            raise ValueError('verified branch feedback is required before revision')
        feedback_id = f'{self.key}-{project}-feedback'
        run = self.run(project)
        item = next((item for item in run.get('feedback', [])
                     if item.get('feedback_id') == feedback_id), None)
        if (run.get('run_id') != run_id or run.get('branch_ref') != branch
                or not item or item.get('target_commit_sha') != target
                or item.get('delivery_state') != 'delivered'):
            raise ValueError('feedback is not delivered on this Run branch and commit')
        step_id = 'feedback_'+uuid.uuid5(uuid.NAMESPACE_URL,
            f'https://horde.sh/installations/local/runs/{run_id}/feedback/{feedback_id}/{target}').hex

        def readback():
            inspected = self.bridge(project, 'inspect', {})
            steps = inspected.get('steps', [])
            existing = next((step for step in steps if step.get('name') == step_id), None)
            native = [step for step in steps if isinstance(step.get('name'), str)
                and step['name'] not in baseline['agent_steps']
                and re.fullmatch(r'.+\.followup-[0-9a-f]{8}', step['name'])]
            if len(native) > 1 or (native and existing):
                raise ValueError('multiple feedback revision workers require reconciliation')
            notified = any(worker.get('status') == 'notified'
                           for worker in inspected.get('workers', []))
            return inspected, existing, (native[0] if native else None), notified

        deadline = time.monotonic()+wait_seconds
        while True:
            inspected, existing, native, notified = readback()
            if native:
                return self.record(project, 'feedback_revision_scheduled', started,
                    {'run_id': run_id, 'branch_ref': branch, 'target_commit_sha': target,
                     'revision_step_id': native['name'], 'revision_source': 'horde_wake'})
            if existing or not notified:
                break
            if time.monotonic() >= deadline:
                raise AwaitingProgress('notified worker is scheduling feedback revision')
            time.sleep(2)

        summary = self.bridge(project, 'summary', {})
        review = next((step for step in summary.get('steps', [])
                       if step.get('name') == 'review'), None)
        if (summary.get('status') not in ('running', 'succeeded')
                or (summary.get('run') or {}).get('branch_ref') != branch
                or (summary.get('run') or {}).get('head_commit_sha') != target
                or run.get('head_commit_sha') != target
                or not review or review.get('state') != 'succeeded'):
            raise ValueError('Run must finish review at the feedback commit before revision')
        source = next((step for step in inspected.get('steps', [])
                       if step.get('name') == 'implement'), None)
        source_spec = source.get('spec') if source else None
        source_spec = json.loads(source_spec) if isinstance(source_spec, str) else source_spec
        if not isinstance(source_spec, dict) or source_spec.get('kind') != 'agent':
            raise ValueError('original agent step specification is unavailable')
        spec = {**source_spec, 'id': step_id, 'kind': 'agent',
                'needs': ['review'], 'role': source_spec['role'],
                'scope': source_spec['scope'], 'when': None, 'attempts': 1,
                'instructions': (FEEDBACK[project]+' The feedback targets exact commit '+target+
                    '. Continue this existing Run branch; do not submit another Run or create a PR.'),
                'acceptance': ['cargo test --locked passes',
                               'revision committed on this same Run branch'],
                'output_types': {}, 'artifacts': []}
        _, latest_existing, latest_native, latest_notified = readback()
        if latest_native:
            return self.record(project, 'feedback_revision_scheduled', started,
                {'run_id': run_id, 'branch_ref': branch, 'target_commit_sha': target,
                 'revision_step_id': latest_native['name'], 'revision_source': 'horde_wake'})
        if latest_notified and not latest_existing:
            raise AwaitingProgress('notified worker is scheduling feedback revision')
        existing = latest_existing
        if not existing and summary.get('status') != 'succeeded':
            raise AwaitingProgress('Run is still scheduling feedback revision')
        if existing:
            observed = existing.get('spec')
            observed = json.loads(observed) if isinstance(observed, str) else observed
            if not isinstance(observed, dict) or any(observed.get(key) != spec.get(key)
                for key in ('id', 'kind', 'needs', 'instructions', 'scope', 'role')):
                raise ValueError('feedback revision step ID belongs to another workflow spec')
        else:
            try:
                self.bridge(project, 'add_steps', {'steps': [spec]})
            except (ValueError, OSError, urllib.error.URLError):
                if not readback()[1]:
                    raise
            if not readback()[1]:
                raise ValueError('feedback revision was not recorded on this Run')
        return self.record(project, 'feedback_revision_scheduled', started,
            {'run_id': run_id, 'branch_ref': branch, 'target_commit_sha': target,
             'revision_step_id': step_id, 'revision_source': 'explicit_step'})

    def wait(self, project, wait_seconds):
        started = time.monotonic()
        deadline = started+wait_seconds
        while True:
            summary = self.bridge(project, 'summary', {})
            if summary.get('status') == 'succeeded':
                branch = summary.get('run') or {}
                head = branch.get('head_commit_sha')
                previous = next((entry.get('target_commit_sha') for entry in reversed(self.receipt['stages'])
                                 if entry['stage'] == 'feedback' and entry['project_id'] == self.project_id(project)), None)
                seed = next((entry.get('commit_sha') for entry in self.receipt['stages']
                             if entry['stage'] == 'seed' and entry['project_id'] == self.project_id(project)), None)
                if previous and head == previous:
                    if time.monotonic() >= deadline:
                        raise AwaitingProgress('feedback revision has not committed yet; repeat wait on this Run')
                    time.sleep(5)
                    continue
                if previous:
                    baseline = self.receipt.get('feedback_baselines', {}).get(project)
                    new_agent_steps = [step for step in summary.get('steps', [])
                        if baseline and step.get('kind') == 'agent'
                        and step.get('name') not in baseline['agent_steps']
                        and step.get('state') == 'succeeded' and step.get('attempts', 0) > 0]
                    if not new_agent_steps:
                        if time.monotonic() >= deadline:
                            raise AwaitingProgress('feedback has no completed agent revision step')
                        time.sleep(5)
                        continue
                if not head or head == seed:
                    raise ValueError('worker finished without a changed committed branch')
                return self.record(project, 'worker_completed', started, branch)
            if summary.get('status') in ('failed', 'cancelled'):
                raise ValueError('worker is held; repair and resume this same Run')
            if time.monotonic() >= deadline:
                raise AwaitingProgress('worker still running; repeat wait without submitting another Run')
            time.sleep(5)

    def recover(self, project):
        """Recover validated agent-authored work in a failed step through Horde."""
        started = time.monotonic()
        pending = self.receipt.setdefault('recovery_requests', {}).get(project)
        completed = next((stage for stage in reversed(self.receipt['stages'])
            if pending and stage.get('stage') == 'agent_work_recovered'
            and stage.get('idempotency_key') == pending['request']['idempotency_key']
            and stage.get('signals_observation_id')), None)
        if completed:
            del self.receipt['recovery_requests'][project]
            local_stack.write_private(self.receipt_path, self.receipt)
            pending = None
            if self.bridge(project, 'summary', {}).get('status') not in ('failed', 'blocked'):
                return safe_identity(completed)
        if pending:
            if pending['run_id'] != self.receipt['projects'][project].get('run_id'):
                raise ValueError('saved recovery belongs to another Run')
        else:
            summary = self.bridge(project, 'summary', {})
            failed = [step for step in summary.get('steps', [])
                      if step.get('kind') == 'agent' and step.get('state') == 'failed']
            if summary.get('status') not in ('failed', 'blocked') or len(failed) != 1:
                raise ValueError('recovery requires this Run to have one failed agent step')
            step_name = failed[0].get('name')
            if not isinstance(step_name, str) or not re.fullmatch(r'[A-Za-z0-9._-]+', step_name):
                raise ValueError('failed agent step has an invalid name')
            run = summary.get('run') or {}
            head = run.get('head_sha') or run.get('head_commit_sha')
            if not isinstance(head, str) or not SHA.fullmatch(head):
                raise ValueError('failed Run lacks an exact branch head')
            if run.get('run_id') != self.receipt['projects'][project].get('run_id'):
                raise ValueError('failed Run identity changed')
            expected_branch = self.receipt['projects'][project].get('branch_ref')
            if expected_branch and run.get('branch_ref') != expected_branch:
                raise ValueError('failed Run branch changed')
            worker_head = self.failed_worker_head(project, run['run_id'], step_name)
            key = str(uuid.uuid5(uuid.NAMESPACE_URL,
                f'https://horde.sh/installations/local/runs/{run["run_id"]}/recover/{step_name}/{worker_head}/{head}'))
            pending = {'run_id': run['run_id'], 'branch_ref': run['branch_ref'],
                'request': {'step': step_name, 'expected_worker_head': worker_head,
                            'expected_run_head': head, 'validation': ['cargo', 'test', '--locked'],
                            'idempotency_key': key}}
            self.receipt['recovery_requests'][project] = pending
            local_stack.write_private(self.receipt_path, self.receipt)
        request = pending['request']
        response = self.bridge(project, 'run_recover_step', request)
        new_head = response.get('run_head_sha')
        worker_head = response.get('worker_commit_sha')
        tree = response.get('tree_sha')
        if (response.get('recovered') is not True or not isinstance(new_head, str)
                or not SHA.fullmatch(new_head) or new_head == request['expected_run_head']
                or not isinstance(worker_head, str) or not SHA.fullmatch(worker_head)
                or worker_head in (request['expected_worker_head'], new_head)
                or not SHA.fullmatch(tree or '')
                or response.get('idempotency_key') != request['idempotency_key']
                or response.get('branch_ref') != pending['branch_ref']):
            raise ValueError('Horde did not recover a changed commit on this Run branch')
        if self.integrated_tree(project, pending['run_id'], new_head) != tree:
            raise ValueError('recovered Run tree differs from the merged branch tree')
        recorded = self.record(project, 'agent_work_recovered', started, response)
        del self.receipt['recovery_requests'][project]
        local_stack.write_private(self.receipt_path, self.receipt)
        return recorded

    def failed_worker_head(self, project, run_id, step_name):
        """Pin the latest failed agent worker from Horde's scoped inspection."""
        inspection = self.bridge(project, 'inspect', {})
        steps = [step for step in inspection.get('steps', []) if step.get('name') == step_name]
        if len(steps) != 1 or steps[0].get('state') != 'failed':
            raise ValueError('failed agent worker could not be identified')
        attempts = [attempt for attempt in inspection.get('attempts', [])
                    if attempt.get('step') == steps[0].get('id')]
        if not attempts or attempts[-1].get('state') != 'failed':
            raise ValueError('latest agent attempt is not failed')
        worker_id = attempts[-1].get('worker')
        try:
            if str(uuid.UUID(worker_id)) != worker_id:
                raise ValueError('invalid worker identity')
        except (ValueError, TypeError, AttributeError):
            raise ValueError('invalid worker identity') from None
        workers = [worker for worker in inspection.get('workers', [])
                   if worker.get('id') == worker_id and worker.get('step') == steps[0].get('id')]
        if len(workers) != 1 or workers[0].get('status') not in ('failed', 'stopped'):
            raise ValueError('latest failed worker could not be identified')
        expected = f'/workspace/.horde-workspaces/{self.project_id(project)}/{run_id}/{worker_id}'
        if workers[0].get('workspace') != expected:
            raise ValueError('failed worker workspace is outside this Run')
        command = local_stack.compose_command('local', self.state) + [
            'exec', '-T', 'deliver', 'git', '-C', expected, 'rev-parse', 'HEAD']
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        head = result.stdout.strip()
        if result.returncode or not SHA.fullmatch(head):
            raise ValueError('failed worker head could not be verified')
        return head

    def integrated_tree(self, project, run_id, commit):
        """Read the merged Run tree without changing or committing source."""
        if not re.fullmatch(r'[A-Za-z0-9._-]+', run_id) or not SHA.fullmatch(commit):
            raise ValueError('invalid Run source identity')
        repo = f'/data/horde/projects/{self.project_id(project)}/workspaces/{run_id}/integrated'
        command = local_stack.compose_command('local', self.state) + [
            'exec', '-T', 'deliver', 'git', '-C', repo, 'rev-parse', commit+'^{tree}']
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        tree = result.stdout.strip()
        if result.returncode or not SHA.fullmatch(tree):
            raise ValueError('could not verify merged Run tree')
        return tree

    def integrate(self, project):
        started = time.monotonic()
        main = self.bridge(project, 'run_main_head', {})
        summary = self.bridge(project, 'summary', {})
        branch = summary.get('run') or {}
        head = branch.get('head_commit_sha') or branch.get('head_sha') or branch.get('commit_sha')
        if not head:
            raise ValueError('Delivery summary did not expose branch head')
        response = self.bridge(project, 'run_integrate_main', {
            'expected_head': head, 'expected_main_head': main['expected_main_head']})
        return self.record(project, 'integrated', started, response)

    def publish(self, project, builder_image, runtime_image):
        identity = self.receipt['projects'].get(project, {})
        request = {'scope': 'local', 'project_id': self.project_id(project), 'project_slug': project, 'run_id': identity.get('run_id'),
                   'built_commit': identity.get('head_sha'), 'tree_sha': identity.get('tree_sha'),
                   'builder_image': builder_image, 'runtime_image': runtime_image}
        if not all(request.values()):
            raise ValueError('publication requires an integrated Run and pinned builder/runtime')
        script = (local_stack.ROOT / 'examples/local-projects/publish_inside.py').read_text()
        command = local_stack.compose_command('local', self.state) + ['exec', '-T', 'deliver', 'python3', '-c', script]
        probe = subprocess.run(command, input=json.dumps({**request, 'mode': 'probe'}), text=True,
                               stdout=subprocess.PIPE, stderr=None)
        if probe.returncode:
            raise ValueError('Local sandbox artifact reuse probe failed')
        reuse = json.loads(probe.stdout)
        if type(reuse.get('reused')) is not bool:
            raise ValueError('Local sandbox artifact reuse probe returned invalid state')
        if not reuse['reused']:
            admission = local_stack.artifact_admission('local', self.state)
            if not admission['admitted']:
                raise ValueError('scoped registry publication paused at artifact admission threshold')
            request['registry_admission'] = {'scope': 'local', 'admitted': True,
                                             'checked_at': time.time()}
        result = subprocess.run(command, input=json.dumps(request), text=True,
                                stdout=subprocess.PIPE, stderr=None)
        if result.returncode:
            raise ValueError('Local sandbox publication failed')
        receipt = json.loads(result.stdout)
        output = self.state / 'acceptance' / f'{self.key}-{project}-build-{request["built_commit"]}.json'
        local_stack.write_private(output, receipt)
        builds = self.receipt.setdefault('build_measurements', {}).setdefault(project, [])
        builds.append({'built_commit': receipt['built_commit'], 'artifact_digest': receipt['image'],
                       'wall_seconds': receipt['wall_seconds'], 'reused': receipt['reused'],
                       'measurement': 'subsequent_checkpoint' if builds else 'first_checkpoint'})
        self.record(project, 'built', time.monotonic()-receipt['wall_seconds'],
                    {'commit_sha': receipt['built_commit'], 'tree_sha': receipt['tree_sha'],
                     'artifact_digest': receipt['image'], 'run_id': request['run_id']})
        return output

    def checkpoint(self, project, build_receipt):
        started = time.monotonic()
        build = json.loads(Path(build_receipt).read_text())
        identity = self.receipt['projects'].get(project, {})
        head = identity.get('head_sha') or identity.get('head_commit_sha')
        if not head or build.get('built_commit') != head or build.get('tree_sha') != identity.get('tree_sha'):
            raise ValueError('build receipt does not match the integrated branch checkpoint')
        if build.get('platform') != 'linux/arm64' or not DIGEST.fullmatch(build.get('image', '')):
            raise ValueError('build receipt requires an immutable native artifact')
        prefix = f'127.0.0.1:{self.base+50}/local/{project}@'
        alternate = f'localhost:{self.base+50}/local/{project}@'
        internal = f'registry:5000/local/{project}@'
        if not build['image'].startswith((prefix, alternate, internal)):
            raise ValueError('artifact belongs to another registry or project')
        artifact = 'registry:5000/local/'+project+'@'+build['image'].split('@', 1)[1]
        response = self.bridge(project, 'run_checkpoint', {
            'expected_head': head, 'expected_main_head': identity['expected_main_head'],
            'artifact_digest': artifact, 'build_id': f'{self.key}-{project}-{head}',
            'validation': ['cargo', 'test', '--locked'],
            'idempotency_key': f'{self.key}-{project}-checkpoint-{head}'})
        self.bridge(project, 'run_publish', {'expected_head': head})
        # The signed raw payload remains in the services; receipts contain identity only.
        return self.record(project, 'checkpoint', started, {'commit_sha': head, 'artifact_digest': artifact,
                           'validation_id': response.get('validation_id')})

    def ready_preview(self, project, wait_seconds):
        deadline = time.monotonic()+wait_seconds
        while True:
            run = self.run(project)
            preview = run.get('preview') or {}
            head = run.get('head_commit_sha')
            if (preview and not preview.get('stale') and head
                    and preview.get('commit_sha') == head == run.get('validated_sha')
                    and preview.get('artifact_digest') == self.receipt['projects'][project].get('artifact_digest')):
                self.verify_app(project, preview['url'], preview['commit_sha'], preview['artifact_digest'])
                return run, preview
            if time.monotonic() >= deadline:
                raise AwaitingProgress('verified preview is not ready; checkpoint and retry')
            time.sleep(2)

    def preview(self, project, wait_seconds):
        started = time.monotonic()
        run, preview = self.ready_preview(project, wait_seconds)
        return self.record(project, 'preview_verified', started,
                           {'run_id': run['run_id'], **safe_identity(preview)})

    def release(self, project, wait_seconds):
        started = time.monotonic()
        run, preview = self.ready_preview(project, wait_seconds)
        required = ('validation_id', 'validated_sha')
        if not all(run.get(key) for key in required):
            raise ValueError('Run lacks verified checkpoint identity')
        self.verify_app(project, preview['url'], preview['commit_sha'], preview['artifact_digest'])
        path = '/adam/v1/runs/'+run['run_id']
        acceptance_key = f'{self.key}-{project}-accept-'+hashlib.sha256(preview['preview_id'].encode()).hexdigest()[:16]
        payload = {'tenant_id': 'local', 'project_id': self.project_id(project),
                   'idempotency_key': acceptance_key, 'commit_sha': run['validated_sha'],
                   'validation_id': run['validation_id'], 'preview_id': preview['preview_id'],
                   'artifact_digest': preview['artifact_digest']}
        self.request('POST', 1, path+'/accept', payload, self.credentials['human'])
        expected = self.receipt['projects'][project]['expected_main_head']
        promotion = {'tenant_id': 'local', 'project_id': self.project_id(project),
                     'acceptance_idempotency_key': acceptance_key,
                     'idempotency_key': f'{self.key}-{project}-release-{run["validated_sha"]}',
                     'expected_main_head': expected}
        response = self.request('POST', 1, path+'/promote', promotion, self.credentials['human'], timeout=600)
        if response.get('state') != 'succeeded':
            self.record(project, 'promotion_held', started, response)
            raise ValueError('promotion is not verified; inspect the release state')
        if response.get('validated_tree_sha') != self.receipt['projects'][project].get('tree_sha'):
            raise ValueError('release merge tree differs from the verified build tree')
        if response.get('artifact_digest') != preview['artifact_digest'] or response.get('commit_sha') != run['validated_sha']:
            raise ValueError('release identity differs from the reviewed checkpoint')
        if response.get('merge_commit_sha') == response.get('commit_sha') or not SHA.fullmatch(response.get('merge_commit_sha') or ''):
            raise ValueError('release did not record a separate merge commit')
        app_url = f'http://127.0.0.1:{self.base+20+PROJECTS.index(project)}'
        self.verify_app(project, app_url, run['validated_sha'], preview['artifact_digest'])
        replay = self.request('POST', 1, path+'/promote', promotion, self.credentials['human'], timeout=600)
        if safe_identity(response) != safe_identity(replay):
            raise ValueError('promotion replay changed verified release identity')
        self.record(project, 'released', started, response)
        # This only certifies deterministic promotion. Real agent execution and
        # Foundry self-promotion require separate evidence and remain false.
        return response

    def verify_app(self, project, base, commit, digest):
        url = urllib.parse.urlsplit(base)
        if url.scheme != 'http' or url.hostname not in ('127.0.0.1', 'localhost') or url.username or url.password:
            raise ValueError('example endpoint must be loopback HTTP')
        for path in ('/healthz', '/identity'):
            with urllib.request.urlopen(base.rstrip('/')+path, timeout=10) as response:
                body = response.read(65537)
                if response.status != 200 or len(body) > 65536:
                    raise ValueError('example health or identity failed')
            if path == '/identity':
                identity = json.loads(body)
                if (identity.get('project'), identity.get('built_commit'), identity.get('image_digest')) != (project, commit, digest):
                    raise ValueError('example runtime differs from the reviewed artifact')

    def verify_aggregate_evidence(self, foundry, pins):
        if not foundry.get('component_promotion_verified'):
            raise ValueError('Foundry component promotion is not verified')
        promoted = [stage for stage in foundry.get('stages', [])
                    if stage.get('stage') == 'local_component_promoted']
        if not promoted or pins.get('images', {}).get('signals') != promoted[-1].get('artifact_digest'):
            raise ValueError('Local Signals pin differs from Foundry promotion')
        identities = []
        for project in PROJECTS:
            identity = self.receipt.get('projects', {}).get(project, {})
            run_id = identity.get('run_id')
            stages = [stage.get('stage') for stage in self.receipt.get('stages', [])
                      if stage.get('run_id') == run_id] if run_id else []
            if 'released' not in stages:
                raise ValueError(project+' missing released stage')
            if (stages.count('worker_completed') < 2 or stages.count('preview_verified') < 2
                    or 'feedback' not in stages or 'feedback_revision_scheduled' not in stages):
                raise ValueError(project+' lacks agent feedback and preview evidence')
            builds = self.receipt.get('build_measurements', {}).get(project, [])
            if len(builds) < 2 or builds[-1].get('built_commit') != identity.get('commit_sha'):
                raise ValueError(project+' lacks reviewed incremental build')
            if not SHA.fullmatch(identity.get('tree_sha') or ''):
                raise ValueError(project+' lacks validated tree')
            if (not SHA.fullmatch(identity.get('merge_commit_sha') or '')
                    or identity['merge_commit_sha'] == identity.get('commit_sha')):
                raise ValueError(project+' lacks distinct merge commit')
            if not DIGEST.fullmatch(identity.get('artifact_digest') or ''):
                raise ValueError(project+' lacks immutable artifact')
            identities.append((run_id, identity.get('branch_ref'), identity['artifact_digest']))
        if len(set(identities)) != len(PROJECTS) or len({item[0] for item in identities}) != len(PROJECTS):
            raise ValueError('Local projects share Run identity')

    def verify_cross_project_denial(self, destination, caller):
        try:
            self.request('POST', 2,
                f'/v1/projects/{self.project_id(destination)}/operations/summary',
                {'task': self.receipt['projects'][destination]['run_id']},
                self.credentials['bridge'][caller])
        except ValueError as error:
            if str(error) in ('HTTP stage held: status 401', 'HTTP stage held: status 403'):
                return
            raise
        raise ValueError('cross-project Bridge grant unexpectedly allowed')

    def verify_suite(self, foundry_state):
        foundry = json.loads((Path(foundry_state) / 'acceptance' / 'signals-accept-001.json').read_text())
        pins = json.loads((self.state / 'images.json').read_text())
        self.verify_aggregate_evidence(foundry, pins)
        report = {'schema_version': 1, 'scope': 'local', 'foundry_signals_digest': pins['images']['signals'],
                  'projects': {}}
        for project in PROJECTS:
            identity = self.receipt['projects'][project]
            run = self.run(project)
            association = run.get('release_association') or {}
            expected = (identity['commit_sha'], identity['tree_sha'], identity['merge_commit_sha'],
                        identity['artifact_digest'])
            actual = (association.get('built_commit_sha'), association.get('validated_tree_sha'),
                      association.get('merge_commit_sha'), association.get('artifact_digest'))
            if run.get('state') != 'released' or expected != actual or run.get('released_digest') != expected[3]:
                raise ValueError(project+' live Release association differs from reviewed checkpoint')
            endpoint = f'http://127.0.0.1:{self.base+20+PROJECTS.index(project)}'
            self.verify_app(project, endpoint, expected[0], expected[3])
            repository = self.state / 'repositories' / project
            remote = f'http://127.0.0.1:{self.base+5}/local/{project}.git'
            if git(repository, 'remote', 'get-url', 'origin') != remote:
                raise ValueError(project+' WALGIT remote changed')
            git(repository, 'fetch', 'origin', 'main', token=self.credentials['git_operator'])
            if (git(repository, 'rev-parse', 'FETCH_HEAD') != expected[2]
                    or git(repository, 'rev-parse', 'FETCH_HEAD^{tree}') != expected[1]):
                raise ValueError(project+' WALGIT main differs from reviewed tree')
            observations = self.request('GET', 4, '/v1/observations?'+urllib.parse.urlencode({
                'project_id': self.project_id(project)}), token=self.credentials['signals'],
                extra_headers={'X-Tenant-ID': 'local'}).get('items', [])
            if any(item.get('project_id') != self.project_id(project) for item in observations):
                raise ValueError(project+' Signals project isolation failed')
            if not any(item.get('run_id') == run['run_id'] and
                       item.get('kind') == 'local.acceptance.released' for item in observations):
                raise ValueError(project+' Signals release observation missing')
            built = [stage for stage in self.receipt['stages'] if stage.get('run_id') == run['run_id']
                     and stage.get('stage') == 'built' and stage.get('commit_sha') == expected[0]]
            checkpoint = [stage for stage in self.receipt['stages']
                          if stage.get('project_id') == self.project_id(project)
                          and stage.get('stage') == 'checkpoint'
                          and stage.get('commit_sha') == expected[0]]
            preview = [stage for stage in self.receipt['stages'] if stage.get('run_id') == run['run_id']
                       and stage.get('stage') == 'preview_verified' and stage.get('commit_sha') == expected[0]]
            release = [stage for stage in self.receipt['stages'] if stage.get('run_id') == run['run_id']
                       and stage.get('stage') == 'released']
            if not built or not checkpoint or not preview or not release:
                raise ValueError(project+' timing evidence is incomplete')
            warm_to_preview = (built[-1]['wall_seconds']+checkpoint[-1]['wall_seconds']
                               +preview[-1]['wall_seconds'])
            deployment = release[-1]['wall_seconds']
            if warm_to_preview >= 60 or deployment >= 15:
                raise ValueError(project+' missed warm-preview or digest-deployment target')
            report['projects'][project] = {'run_id': run['run_id'], 'built_commit': expected[0],
                                          'reviewed_tree': expected[1], 'merge_commit': expected[2],
                                          'deployed_digest': expected[3], 'health_verified': True,
                                          'signals_release_observed': True,
                                          'warm_build_and_preview_seconds': round(warm_to_preview, 3),
                                          'deployment_seconds': deployment}
        for index, project in enumerate(PROJECTS):
            self.verify_cross_project_denial(project, PROJECTS[(index+1) % len(PROJECTS)])
        report['cross_project_bridge_denial_verified'] = True
        self.receipt['end_to_end_verified'] = True
        local_stack.write_private(self.receipt_path, self.receipt)
        local_stack.write_private(self.state / 'acceptance' / (self.key+'-post-promotion.json'), report)
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=('seed', 'workspace', 'submit', 'agent', 'status', 'wait', 'recover', 'feedback', 'continue-feedback', 'integrate', 'publish', 'checkpoint', 'preview', 'release', 'verify-suite'))
    parser.add_argument('--state-dir', type=Path, required=True)
    parser.add_argument('--key', required=True)
    parser.add_argument('--project', choices=PROJECTS, required=True)
    parser.add_argument('--build-receipt', type=Path)
    parser.add_argument('--builder-image')
    parser.add_argument('--runtime-image')
    parser.add_argument('--foundry-state-dir', type=Path)
    parser.add_argument('--wait-seconds', type=int, default=60)
    args = parser.parse_args()
    driver = Acceptance(args.state_dir, args.key)
    operation_started = time.monotonic()
    try:
        if args.operation == 'checkpoint':
            if not args.build_receipt:
                parser.error('checkpoint requires --build-receipt from the explicit publisher')
            driver.checkpoint(args.project, args.build_receipt)
        elif args.operation == 'seed':
            local_stack.register_git('local', args.state_dir)
            driver.seed(args.project)
        elif args.operation == 'publish':
            if not args.builder_image or not args.runtime_image:
                parser.error('publish requires --builder-image and --runtime-image pinned digests')
            driver.publish(args.project, args.builder_image, args.runtime_image)
        elif args.operation == 'wait':
            driver.wait(args.project, args.wait_seconds)
        elif args.operation == 'agent':
            driver.agent(args.project, args.wait_seconds)
        elif args.operation == 'preview':
            driver.preview(args.project, args.wait_seconds)
        elif args.operation == 'feedback':
            driver.feedback(args.project, args.wait_seconds)
        elif args.operation == 'continue-feedback':
            driver.continue_feedback(args.project, args.wait_seconds)
        elif args.operation == 'release':
            driver.release(args.project, args.wait_seconds)
        elif args.operation == 'verify-suite':
            if not args.foundry_state_dir:
                parser.error('verify-suite requires --foundry-state-dir')
            driver.verify_suite(args.foundry_state_dir)
        elif args.operation == 'status':
            driver.record(args.project, 'observed', time.monotonic(), driver.run(args.project))
        else:
            getattr(driver, args.operation)(args.project)
    except AwaitingProgress:
        driver.record(args.project, args.operation+'_pending', operation_started,
                      {'run_id': driver.receipt['projects'].get(args.project, {}).get('run_id')})
        print(json.dumps({'receipt': str(driver.receipt_path), 'pending': True, 'end_to_end_verified': False}))
        return
    except (ValueError, OSError, KeyError, urllib.error.URLError):
        driver.record(args.project, args.operation+'_failed', operation_started,
                      {'run_id': driver.receipt['projects'].get(args.project, {}).get('run_id')})
        raise
    print(json.dumps({'receipt': str(driver.receipt_path),
                      'end_to_end_verified': driver.receipt['end_to_end_verified']}))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, KeyError, urllib.error.URLError) as error:
        # Do not print HTTP responses, subprocess environments, or raw secrets.
        if isinstance(error, ValueError):
            raise SystemExit(str(error)) from None
        raise SystemExit('Acceptance stage failed; inspect scoped service status and retry safely') from None
