"""The local installer must not turn deployment into a build or leak scope."""
import importlib.util
import http.cookiejar
import urllib.request
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location('local_stack', Path(__file__).parents[1] / 'scripts/local_stack.py')
local_stack = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(local_stack)


class LocalStackTests(unittest.TestCase):
    def lock(self):
        return {'schema_version': 1, 'platform': 'linux/arm64', 'images': {
            name: f'localhost:17500/{name}@sha256:' + 'a' * 64
            for name in local_stack.REQUIRED_IMAGES + local_stack.OPTIONAL_IMAGES}}

    def test_digest_lock_rejects_tags_and_incomplete_images(self):
        value = self.lock()
        local_stack.validate_lock(value)
        value['images']['discover'] = 'adam:latest'
        with self.assertRaises(ValueError):
            local_stack.validate_lock(value)
        value = self.lock()
        del value['images']['signals']
        with self.assertRaises(ValueError):
            local_stack.validate_lock(value)

    def test_init_private_and_idempotent(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / 'local'
            local_stack.initialize('local', root)
            first = (root / 'credentials.json').read_bytes()
            local_stack.initialize('local', root)
            self.assertEqual(first, (root / 'credentials.json').read_bytes())
            self.assertEqual(root.stat().st_mode & 0o777, 0o700)
            self.assertEqual((root / 'credentials.json').stat().st_mode & 0o777, 0o600)
            self.assertNotIn('ANTHROPIC_API_KEY', (root / 'config/discover.env').read_text())

    def test_scopes_have_distinct_ports_volumes_and_credentials(self):
        with tempfile.TemporaryDirectory() as directory:
            stacks = []
            credentials = []
            for scope in ('foundry', 'local'):
                root = Path(directory) / scope
                local_stack.initialize(scope, root)
                stacks.append(local_stack.render(scope, root, self.lock()))
                credentials.append(json.loads((root / 'credentials.json').read_text()))
            self.assertNotEqual(credentials[0], credentials[1])
            self.assertNotEqual(stacks[0]['name'], stacks[1]['name'])
            self.assertNotEqual(stacks[0]['services']['discover']['ports'], stacks[1]['services']['discover']['ports'])
            for stack in stacks:
                for service in stack['services'].values():
                    self.assertNotIn('build', service)
                    self.assertEqual(service['pull_policy'], 'never')
                    for port in service.get('ports', []):
                        self.assertTrue(port.startswith('127.0.0.1:'))
                    for volume in service.get('volumes', []):
                        self.assertNotIn('/var/run/docker.sock', str(volume))
                self.assertTrue(stack['services']['sandbox-docker']['privileged'])
                self.assertNotIn('control', stack['services']['sandbox-docker']['networks'])
                self.assertNotIn('execution', stack['services']['discover']['networks'])
                self.assertEqual(stack['services']['clickstack']['profiles'], ['clickstack'])

    def test_state_lease_blocks_concurrent_manifest_mutation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with local_stack.state_lease(root):
                with self.assertRaisesRegex(ValueError, 'lease is held'):
                    with local_stack.state_lease(root, timeout_seconds=0):
                        self.fail('second exclusive lease was granted')
            with local_stack.state_lease(root, timeout_seconds=0):
                self.assertEqual((root / '.stack.lock').stat().st_mode & 0o777, 0o600)

    def test_deploy_does_not_build_pull_or_replace_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / 'local'
            local_stack.initialize('local', root)
            lock = self.lock()
            local_stack.write_private(root / 'images.json', lock)
            with patch.object(local_stack, 'run') as execute, patch.object(local_stack, 'check_disk'), patch.object(local_stack, 'check_docker_disk'):
                local_stack.deploy('local', root)
                command = execute.call_args.args[0]
                self.assertIn('--no-build', command)
                self.assertIn('--pull', command)
                self.assertEqual(command[command.index('--pull') + 1], 'never')
            self.assertEqual(json.loads((root / 'images.json').read_text()), lock)

    def test_foundry_pool_removes_only_eligible_role_pins_and_raises_project_slots(self):
        account = 'c95bae07-769c-4e73-9945-6ccc17b27c40'
        second = '0d7dcce7-2d5a-4a13-958e-56389a4e46f4'
        config = 'concurrency = 1\n[providers.codex]\nkind = "codex"\n'
        for role in ('planner', 'worker', 'reviewer', 'native', 'codex'):
            config += f'[executors.{role}]\nprovider = "codex"\naccount = "{account}"\n'
        with self.assertRaisesRegex(ValueError, 'two ready'):
            local_stack.foundry_pool_config(config, [account])
        changed = local_stack.foundry_pool_config(config, [account, second])
        self.assertIn('concurrency = 2', changed)
        self.assertNotIn('account = ', changed)
        self.assertEqual(changed.count('provider = "codex"'), 5)
        self.assertEqual(local_stack.foundry_pool_config(changed, [account, second]), changed)
        with self.assertRaisesRegex(ValueError, 'eligible'):
            local_stack.foundry_pool_config(config.replace(account, 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa'), [account, second])

    def test_registry_publication_admission_is_scoped_and_pauses_before_limit(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory) / 'local'
            local_stack.initialize('local', state)
            policy = json.loads((state / 'config/artifact-policy.json').read_text())
            self.assertGreater(policy['max_registry_bytes'], policy['estimated_publish_bytes'])
            with patch.object(local_stack, 'scoped_container', return_value='a' * 12) as scoped, patch.object(local_stack, 'run') as execute:
                execute.return_value = '1048576\t/var/lib/registry'
                decision = local_stack.artifact_admission('local', state)
                self.assertTrue(decision['admitted'])
                scoped.assert_called_once_with('local', 'registry')
                self.assertEqual(execute.call_args.args[0][:3], ['docker', 'exec', 'a' * 12])
                execute.return_value = str((policy['max_registry_bytes'] - policy['estimated_publish_bytes']) // 1024 + 1) + '\t/var/lib/registry'
                self.assertFalse(local_stack.artifact_admission('local', state)['admitted'])
            self.assertTrue((state / 'config/artifact-policy.json').stat().st_mode & 0o777 == 0o600)

    def test_execution_profiles_restore_without_provider_account_import(self):
        specification = importlib.util.spec_from_file_location('execution_bootstrap', local_stack.ROOT / 'compose/execution.py')
        execution = importlib.util.module_from_spec(specification)
        specification.loader.exec_module(execution)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            data, home, rustup, target = (root / name for name in ('data', 'home', 'rustup', 'target'))
            rustup.mkdir(); target.mkdir()
            identity = local_stack.project_map('local')['hello']
            account = str(local_stack.uuid.uuid4())
            second = str(local_stack.uuid.uuid4())
            managed = data / 'projects' / identity / 'accounts' / account / 'home'
            managed.mkdir(parents=True)
            auth = managed / '.codex/auth.json'
            auth.parent.mkdir(); auth.write_text('operator-owned-placeholder')
            home.mkdir()
            (home / '.gitconfig').write_text('[user]\n name = Local Operator\n email = operator@example.invalid\n')
            payload = {'scope': 'local', 'projects': [{'id': identity, 'slug': 'hello', 'git_proxy_token': 'x' * 48}]}
            with patch.object(execution, 'DATA_ROOT', data), patch.object(execution, 'DEFAULT_HOME', home), patch.object(execution, 'RUSTUP_ROOT', rustup), patch.object(execution, 'TARGET_ROOT', target):
                execution.configure(payload)
                import sqlite3
                database = sqlite3.connect(data / 'state.sqlite3')
                database.execute('create table accounts(id text, owner_project text, state text, authenticated integer)')
                database.execute('create table account_grants(project text, account text)')
                database.execute('insert into accounts values (?,?,?,?)', (second, identity, 'active', 1))
                database.execute('insert into account_grants values (?,?)', (identity, second))
                database.commit(); database.close()
                local_stack.subprocess.run(['git', 'config', '--file', str(data / 'private/git/config'),
                    '--add', 'credential.http://deliver-bridge:8090/git/hello.useHttpPath', 'true'], check=True)
                execution.configure(payload)
                self.assertEqual(auth.read_text(), 'operator-owned-placeholder')
                self.assertTrue((home / '.gitconfig').is_symlink())
                self.assertTrue((managed / '.rustup').is_symlink())
                self.assertTrue((data / 'projects' / identity / 'accounts' / second / 'home/.rustup').is_symlink())
                self.assertEqual((managed / '.cargo/registry').resolve(), (home / '.cargo/registry').resolve())
                self.assertIn(str(target), (managed / '.cargo/config.toml').read_text())
                codex_config = managed.parent / 'codex/config.toml'
                self.assertIn('writable_roots', codex_config.read_text())
                self.assertIn('/workspace/hello/.git', codex_config.read_text())
                self.assertNotIn('x' * 48, (home / '.gitconfig').read_text())
                self.assertIn('Local Operator', (home / '.gitconfig').read_text())
                (home / '.gitconfig').unlink(); (home / '.rustup').unlink()
                execution.restore()
                self.assertTrue((home / '.gitconfig').is_symlink())
                self.assertTrue((home / '.rustup').is_symlink())
                self.assertEqual(auth.read_text(), 'operator-owned-placeholder')

    def test_git_helper_answers_only_its_project_path(self):
        specification = importlib.util.spec_from_file_location('execution_bootstrap', local_stack.ROOT / 'compose/execution.py')
        execution = importlib.util.module_from_spec(specification)
        specification.loader.exec_module(execution)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            data, home, rustup, target = (root / name for name in ('data', 'home', 'rustup', 'target'))
            rustup.mkdir(); target.mkdir()
            identity = local_stack.project_map('local')['hello']
            with patch.object(execution, 'DATA_ROOT', data), patch.object(execution, 'DEFAULT_HOME', home), patch.object(execution, 'RUSTUP_ROOT', rustup), patch.object(execution, 'TARGET_ROOT', target):
                execution.configure({'scope': 'local', 'projects': [
                    {'id': identity, 'slug': 'hello', 'git_proxy_token': 'x' * 48}]})
            helper = data / 'private/git' / identity / 'helper.py'
            denied = local_stack.subprocess.run(['python3', str(helper), 'get'],
                input='protocol=http\nhost=deliver-bridge:8090\npath=git/notes\n',
                text=True, capture_output=True, check=True)
            allowed = local_stack.subprocess.run(['python3', str(helper), 'get'],
                input='protocol=http\nhost=deliver-bridge:8090\npath=git/hello\n',
                text=True, capture_output=True, check=True)
            self.assertEqual(denied.stdout, '')
            self.assertIn('username=horde', allowed.stdout)
            self.assertIn('password=' + 'x' * 48, allowed.stdout)
            self.assertEqual((helper.parent / 'token').stat().st_mode & 0o777, 0o600)

    def test_host_only_discover_cookie_cannot_reach_local_or_preview(self):
        jar = http.cookiejar.CookieJar(policy=http.cookiejar.DefaultCookiePolicy(
            strict_ns_domain=http.cookiejar.DefaultCookiePolicy.DomainStrictNonDomain))
        cookie = http.cookiejar.Cookie(version=0, name='adam-local', value='test-cookie',
            port=None, port_specified=False, domain='foundry.localhost', domain_specified=False,
            domain_initial_dot=False, path='/', path_specified=True, secure=False,
            expires=None, discard=True, comment=None, comment_url=None,
            rest={'HttpOnly': None, 'SameSite': 'Strict'}, rfc2109=False)
        jar.set_cookie(cookie)
        for url, expected in [('http://foundry.localhost:17300/auth/session', True),
                              ('http://local.localhost:17400/', False),
                              ('http://127.0.0.1:17330/', False),
                              ('http://127.0.0.1:17430/', False)]:
            request = urllib.request.Request(url)
            jar.add_cookie_header(request)
            self.assertEqual(request.has_header('Cookie'), expected)

    def test_deliver_startup_restores_execution_profiles_before_scheduling(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            service = local_stack.render('local', root, self.lock())['services']['deliver']
            self.assertEqual(service['entrypoint'], ['/bin/sh', '/opt/horde-system/entrypoint.sh'])
            self.assertEqual(service['environment'], [
                'HORDE_TRUSTED_LOCAL_RECOVERY=1', 'HORDE_TRUSTED_DOCKER_CODEX=1'])
            targets = {mount['target'] for mount in service['volumes']}
            self.assertIn('/opt/horde-system/execution.py', targets)
            self.assertIn('/opt/horde-system/entrypoint.sh', targets)

    def test_browser_dns_gate_requires_only_loopback_addresses(self):
        response = [(None, None, None, None, ('127.0.0.1', 17300)),
                    (None, None, None, None, ('::1', 17300))]
        with patch.object(local_stack.socket, 'getaddrinfo', return_value=response):
            self.assertTrue(local_stack.browser_origin_resolves_loopback('foundry'))
        response.append((None, None, None, None, ('192.0.2.5', 17300)))
        with patch.object(local_stack.socket, 'getaddrinfo', return_value=response):
            self.assertFalse(local_stack.browser_origin_resolves_loopback('foundry'))

    def test_browser_cookie_host_is_distinct_from_preview_host(self):
        with tempfile.TemporaryDirectory() as directory:
            for scope, port in local_stack.SCOPES.items():
                root = Path(directory) / scope
                local_stack.initialize(scope, root)
                for file in ('discover.env', 'discover-runs.env'):
                    origin = local_stack.read_env_value(root / 'config' / file, 'ADAM_BROWSER_PUBLIC_ORIGIN')
                    self.assertEqual(origin, f'http://{scope}.localhost:{port}')
                release = json.loads((root / 'config/release.json').read_text())
                self.assertTrue(release['projects'][0]['docker_compose']['preview_url'].startswith('http://127.0.0.1:'))

    def test_foundry_signals_component_has_runtime_environment_without_image_secrets(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('foundry', root)
            config = json.loads((root / 'config/release.json').read_text())
            project = config['projects'][0]
            self.assertEqual(project['required_checks'], [['docker', 'build', '--target', 'checks', '.']])
            self.assertIsNone(project['docker_compose']['volume_name'])
            self.assertEqual(local_stack.read_env_value(root / 'config/release.env', 'SIGNALS_PREVIEW_DATABASE_PATH'), '/tmp/signals.sqlite')
            self.assertEqual(project['docker_compose']['runtime_env']['DATABASE_PATH'], 'SIGNALS_PREVIEW_DATABASE_PATH')
            secret = json.loads((root / 'credentials.json').read_text())['signals_preview']
            self.assertNotIn(secret, json.dumps(config))
            self.assertNotIn(secret, json.dumps(local_stack.render('foundry', root, self.lock())))

    def test_trusted_deliver_allows_user_namespaces_and_shares_only_workspace_with_docker(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            services = local_stack.render('local', root, self.lock())['services']
            self.assertEqual(services['deliver']['security_opt'], ['seccomp=unconfined'])
            self.assertIn('HORDE_TRUSTED_DOCKER_CODEX=1', services['deliver']['environment'])
            self.assertNotIn('HORDE_TRUSTED_DOCKER_CODEX', services['deliver-bridge']['environment'])
            self.assertEqual(services['deliver-bridge']['environment']['HORDE_TRUSTED_LOCAL_RECOVERY'], '1')
            self.assertFalse(services['deliver'].get('privileged', False))
            for name, service in services.items():
                if name != 'deliver':
                    self.assertNotIn('seccomp=unconfined', service.get('security_opt', []))
            worker_mount = next(mount for mount in services['deliver']['volumes'] if mount['target'] == '/workspace')
            daemon_mount = next(mount for mount in services['sandbox-docker']['volumes'] if mount['target'] == '/workspace')
            self.assertEqual(worker_mount['source'], daemon_mount['source'])
            self.assertEqual(worker_mount['type'], 'volume')
            daemon_sources = {mount['source'] for mount in services['sandbox-docker']['volumes']}
            self.assertNotIn('deliver-data', daemon_sources)
            self.assertNotIn('discover-data', daemon_sources)

    def test_changed_bind_configuration_triggers_only_its_service_recreation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            before = local_stack.render('local', root, self.lock())
            config = json.loads((root / 'config/bridge.json').read_text())
            config['projects'][0]['token_sha256'] = 'b' * 64
            local_stack.write_private(root / 'config/bridge.json', config)
            after = local_stack.render('local', root, self.lock())
            self.assertNotEqual(before['services']['deliver-bridge']['labels'], after['services']['deliver-bridge']['labels'])
            self.assertEqual(before['services']['sandbox-docker'], after['services']['sandbox-docker'])
            self.assertEqual(before['services']['release'], after['services']['release'])

    def test_signed_contracts_use_uuid_and_source_locations_use_slugs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            identities = local_stack.project_map('local')
            self.assertEqual(json.loads((root / 'project-map.json').read_text()), identities)
            for identity in identities.values():
                self.assertEqual(local_stack.uuid.UUID(identity).version, 5)
            bridge = json.loads((root / 'config/bridge.json').read_text())
            self.assertEqual({project['project_id'] for project in bridge['projects']}, set(identities.values()))
            for name in ('discover.env', 'discover-runs.env'):
                grants = json.loads(local_stack.read_env_value(root / 'config' / name, 'ADAM_RUNS_GRANTS_JSON'))
                self.assertEqual({grant['project_id'] for grant in grants}, set(identities.values()))
                self.assertTrue(all(grant['subject'] == 'local-operator' and
                                    grant['roles'] == ['operator', 'approver', 'release']
                                    for grant in grants))
            repositories = json.loads(local_stack.read_env_value(root / 'config/discover-runs.env', 'ADAM_RUNS_PROJECT_REPOSITORIES_JSON'))
            for repository in repositories:
                slug = local_stack.project_slug('local', repository['project_id'])
                self.assertEqual(repository['repo'], '/workspace/' + slug)
            release = json.loads((root / 'config/release.json').read_text())
            for project in release['projects']:
                slug = local_stack.project_slug('local', project['project_id'])
                self.assertTrue(project['git_remote'].endswith('/local/' + slug + '.git'))
                self.assertEqual(project['allowed_image_prefix'], 'registry:5000/local/' + slug)
            self.assertNotEqual(local_stack.project_map('foundry')['system'], identities['hello'])

    def test_existing_operator_grants_gain_acceptance_and_release_roles_without_token_rotation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / 'foundry'
            local_stack.initialize('foundry', root)
            credentials_before = (root / 'credentials.json').read_bytes()
            for name in ('discover.env', 'discover-runs.env'):
                path = root / 'config' / name
                grants = json.loads(local_stack.read_env_value(path, 'ADAM_RUNS_GRANTS_JSON'))
                for grant in grants:
                    grant['roles'] = ['operator']
                local_stack.update_env(path, {'ADAM_RUNS_GRANTS_JSON': json.dumps(grants)})
            local_stack.initialize('foundry', root)
            self.assertEqual((root / 'credentials.json').read_bytes(), credentials_before)
            for name in ('discover.env', 'discover-runs.env'):
                grants = json.loads(local_stack.read_env_value(root / 'config' / name, 'ADAM_RUNS_GRANTS_JSON'))
                self.assertEqual(grants[0]['roles'], ['operator', 'approver', 'release'])

    def test_project_git_credentials_are_separate_and_release_is_nonadmin(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            credentials = json.loads((root / 'credentials.json').read_text())
            all_tokens = [credentials['git_operator']]
            for kind in ('git_release', 'git_upstream', 'git_proxy'):
                all_tokens.extend(credentials[kind].values())
            self.assertEqual(len(set(all_tokens)), 10)
            proxy = json.loads((root / 'config/git-proxy.json').read_text())
            for project in proxy['projects']:
                key = project['project_id']
                self.assertEqual(project['upstream_token'], credentials['git_upstream'][key])
                self.assertNotEqual(project['upstream_token'], credentials['git_proxy'][key])
            release = json.loads((root / 'config/release.json').read_text())
            for project in release['projects']:
                self.assertTrue(project['atomic_git_http'])
                self.assertEqual(project['git_bearer_token_env'], 'RELEASES_WALGIT_TOKEN_' + local_stack.project_slug('local', project['project_id']).upper())
            self.assertNotIn("WALGIT_TOKEN='", (root / 'config/release.env').read_text())
            walgit = (root / 'config/walgit.toml').read_text()
            self.assertIn('auto_create_on_push = false', walgit)
            self.assertEqual(walgit.count('admin = true'), 1)

    def test_git_policy_locks_main_and_force_push_independently(self):
        policy = local_stack.git_policy('hello')
        rules = {rule['name']: rule for rule in policy['rules']}
        writers = rules['project-writers']['effect']['protect']['bypass']
        self.assertIn('worker:hello', writers)
        self.assertNotIn('worker:notes', writers)
        self.assertNotIn('worker:hello', rules['main-promotion']['effect']['protect']['bypass'])
        self.assertEqual(rules['no-force-push']['effect']['protect']['bypass'], [])
        normalized = json.loads(json.dumps(policy))
        normalized['_comment'] = None
        normalized['rules'][0]['match']['principals'] = []
        self.assertEqual(local_stack.normalize_policy(normalized), policy)
        normalized['rules'].pop()
        self.assertNotEqual(local_stack.normalize_policy(normalized), policy)

    def test_failed_admission_cannot_launch_or_replace_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            local_stack.write_private(root / 'images.json', self.lock())
            with patch.object(local_stack, 'run') as execute, patch.object(local_stack, 'check_disk', side_effect=ValueError('disk admission held')):
                with self.assertRaises(ValueError):
                    local_stack.deploy('local', root)
                execute.assert_not_called()
            self.assertFalse((root / 'compose.json').exists())

    def test_deployment_daemon_and_builder_have_no_shared_storage(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            stack = local_stack.render('local', root, self.lock())
            builder = {mount['source'] for mount in stack['services']['sandbox-docker']['volumes'] if mount['type'] == 'volume'}
            deployment = {mount['source'] for mount in stack['services']['deploy-docker']['volumes']}
            self.assertFalse(builder & deployment)
            projects = json.loads((root / 'config/release.json').read_text())['projects']
            self.assertEqual(len(projects), 3)
            for project in projects:
                target = project['docker_compose']
                self.assertEqual(target['health_host'], 'deploy-docker')
                self.assertTrue(target['preview_url'].startswith('http://127.0.0.1:1743'))
                self.assertEqual(target['health_path'], '/healthz')

    def test_unhealthy_endpoints_are_not_reported_as_full_acceptance(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(local_stack, 'run', return_value='[]'), patch.object(local_stack.urllib.request, 'urlopen', side_effect=OSError('connection refused')):
                result = local_stack.status('local', Path(directory))
            self.assertFalse(result['all_endpoints_healthy'])
            self.assertFalse(result['end_to_end_verified'])
            self.assertEqual(len(result['endpoints']), 8)

    def test_docker_capacity_uses_available_blocks_and_both_scoped_daemons(self):
        self.assertEqual(local_stack.parse_filesystem_free('Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vdb1 100 90 10 90% /data'), 10240)
        with patch.object(local_stack, 'scoped_container', side_effect=['a' * 12, 'b' * 12]) as find, patch.object(local_stack, 'run', return_value='Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vdb1 10000000 1000 9999000 1% /data'):
            result = local_stack.check_docker_disk('local', 4)
        self.assertEqual(find.call_args_list[0].args, ('local', 'sandbox-docker'))
        self.assertEqual(find.call_args_list[1].args, ('local', 'deploy-docker'))
        self.assertEqual(len(result), 2)
        with patch.object(local_stack, 'scoped_container', return_value='a' * 12), patch.object(local_stack, 'run', return_value='Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/vdb1 100 90 10 90% /data'):
            with self.assertRaisesRegex(ValueError, 'disk admission held'):
                local_stack.check_docker_disk('local', 4)

    def test_provider_settings_survive_configuration_refresh(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('foundry', root)
            provider = root / 'config/discover-provider.env'
            local_stack.write_private(provider, 'ANTHROPIC_API_KEY=test-private-value\n')
            local_stack.initialize('foundry', root)
            self.assertEqual(provider.read_text(), 'ANTHROPIC_API_KEY=test-private-value\n')
            settings = json.loads((root / 'config/builder-daemon.json').read_text())
            self.assertEqual(settings['builder']['gc']['defaultKeepStorage'], '16GB')
            self.assertIn("CARGO_HOME='/home/horde/.cargo'", (root / 'config/deliver.env').read_text())

    def test_cache_settings_are_scoped_and_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            policy = json.loads((root / 'config/storage-policy.json').read_text())
            self.assertEqual(policy['min_free_bytes'], 4 * 1024**3)
            self.assertEqual(policy['warning_free_bytes'], 6 * 1024**3)
            self.assertEqual(policy['resume_free_bytes'], 8 * 1024**3)
            self.assertIn('--keep-storage', policy['cleanup_command'])
            self.assertNotIn('system', policy['cleanup_command'])
            local_stack.write_private(root / 'config/builder-daemon.json', {'builder': {'gc': {'enabled': False}}})
            local_stack.initialize('local', root)
            self.assertFalse(json.loads((root / 'config/builder-daemon.json').read_text())['builder']['gc']['enabled'])

    def test_disk_pressure_holds_without_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(local_stack.shutil, 'disk_usage', return_value=(100, 99, 1)):
                with self.assertRaisesRegex(ValueError, 'free'):
                    local_stack.check_disk(Path(directory), 2)

    def test_config_is_outside_checkout(self):
        with self.assertRaisesRegex(ValueError, 'outside'):
            local_stack.initialize('local', local_stack.ROOT / '.local-test')

    def test_foundations_bootstrap_uses_only_supplied_dependency_images(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('foundry', root)
            lock = self.lock()
            lock['images'] = {name: lock['images'][name] for name in ('registry', 'sandbox-docker')}
            stack = local_stack.render('foundry', root, lock, foundations_only=True)
            self.assertEqual(set(stack['services']), {'registry', 'sandbox-docker', 'deploy-docker'})
            self.assertNotIn('discover', stack['services'])
            with self.assertRaises(ValueError):
                local_stack.render('foundry', root, lock)

    def test_optional_ui_images_are_not_required(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            lock = self.lock()
            for name in local_stack.OPTIONAL_IMAGES:
                del lock['images'][name]
            stack = local_stack.render('local', root, lock)
            self.assertNotIn('clickstack', stack['services'])
            self.assertNotIn('mongo', stack['services'])

    def test_state_scope_cannot_be_reused_as_another_installation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('local', root)
            with self.assertRaisesRegex(ValueError, 'another scope'):
                local_stack.render('foundry', root, self.lock())

    def test_walgit_standalone_entrypoint_does_not_append_a_cli_subcommand(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            local_stack.initialize('foundry', root)
            stack = local_stack.render('foundry', root, self.lock())
            server = stack['services']['walgit']
            self.assertEqual(server['entrypoint'], ['tini', '--', 'walgit-server'])
            self.assertEqual(server['command'], ['--config', '/config/walgit.toml'])
            self.assertEqual(server['environment']['WALGIT__CACHE__DIR'], '/data/cache')
            self.assertEqual(server['volumes'][0]['target'], '/data')

    def test_missing_config_blocks_render(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / 'local'
            local_stack.initialize('local', root)
            (root / 'config/release.json').unlink()
            with self.assertRaisesRegex(ValueError, 'release.json'):
                local_stack.render('local', root, self.lock())

if __name__ == '__main__':
    unittest.main()
