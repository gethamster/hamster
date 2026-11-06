"""Focused contracts for production tenant orchestration without remote effects."""
import copy
import hashlib
import uuid
import json
import io
import os
from pathlib import Path
import tempfile
import time
import types
import unittest
from unittest import mock

import release_production_tests as production


class ProductionTests(unittest.TestCase):
    def test_normal_admission_cleanup_is_bound_to_the_exact_release(self):
        release = 'a' * 64
        row = dict(cluster='sandboxes', kind='ValidatingAdmissionPolicy',
                   name='tenant-standard-runtime-' + release[:12], namespace=None, uid='fixture')
        descriptor = dict(schema_version=1, release_id=release, workflow_run_id='123', expires_at=456,
                          systems=dict(project_id='systems', location='us-central1', cluster='systems'),
                          sandboxes=dict(project_id='sandboxes', location='us-central1', cluster='sandboxes'),
                          resources=[row])
        config = dict(preview_host_prefix='pv-r' + release[:12], release_cohort=descriptor)
        record = dict(digest=release, production_test=dict(workflow_run_id='123'))
        self.assertEqual(production.cohort_cleanup_descriptor(record, config), descriptor)
        with mock.patch.dict(os.environ, {'GITHUB_RUN_ID': '999'}):
            self.assertEqual(production.cohort_cleanup_descriptor(dict(digest=release), config), descriptor)
            self.assertEqual(production.cohort_workflow(dict(digest=release), config), 123)
            with self.assertRaisesRegex(ValueError, 'differs from the enrolled release'):
                production.cohort_cleanup_descriptor(
                    dict(digest=release, production_test=dict(workflow_run_id=999)), config)
        descriptor['dns'] = dict(project_id='oss-tenant-network', zone='platform-internal',
                                owner=dict(release_id=release, workflow_run_id='123'),
                                records=[dict(name=prefix + '-r' + release[:12] + '.internal.tryhamster.dev.',
                                              address='10.128.0.' + str(index + 80))
                                         for index, prefix in enumerate(('sandbox-access', 'sandbox-preview', 'openshell'))])
        self.assertEqual(production.cohort_cleanup_descriptor(record, config), descriptor)
        for field, value in (('project_id', 'other-project'), ('owner', dict(release_id=release, workflow_run_id='999'))):
            changed = copy.deepcopy(config)
            changed['release_cohort']['dns'][field] = value
            with self.assertRaisesRegex(ValueError, 'DNS ownership'):
                production.cohort_cleanup_descriptor(record, changed)
        for field, value in (('name', 'sandbox-access.internal.tryhamster.dev.'), ('address', '10.128.0.2'), ('address', '8.8.8.8')):
            changed = copy.deepcopy(config)
            changed['release_cohort']['dns']['records'][0][field] = value
            with self.assertRaises(ValueError):
                production.cohort_cleanup_descriptor(record, changed)
        for field, value in (('name', 'tenant-standard-runtime'), ('cluster', 'systems'), ('namespace', 'tenant')):
            changed = copy.deepcopy(config)
            changed['release_cohort']['resources'][0][field] = value
            with self.assertRaisesRegex(ValueError, 'cleanup resource'):
                production.cohort_cleanup_descriptor(record, changed)

    def test_network_cleanup_preserves_only_exact_uid_bound_cohort_resources(self):
        release = 'a' * 64
        suffix = hashlib.sha256(('release-' + release[:12] + '-gateway').encode()).hexdigest()[:12]
        publisher = 'inventory-' + suffix
        resources = [('ConfigMap', 'openshell-network', 'inventory-' + release[:12] + '-current')]
        resources += [(kind, 'openshell-network', publisher) for kind in
                      ('ServiceAccount', 'ConfigMap', 'PersistentVolumeClaim', 'Deployment',
                       'NetworkPolicy', 'Role', 'RoleBinding')]
        resources += [(kind, 'openshell-network', 'kata-controller-' + suffix)
                      for kind in ('Role', 'RoleBinding')]
        resources += [(kind, 'kata-system', 'kata-guard-reader-' + suffix)
                      for kind in ('Role', 'RoleBinding')]
        resources += [(kind, None, publisher) for kind in ('ClusterRole', 'ClusterRoleBinding')]
        resources += [(kind, None, 'kata-inventory-' + suffix)
                      for kind in ('ValidatingAdmissionPolicy', 'ValidatingAdmissionPolicyBinding')]
        rows = [dict(cluster='sandboxes', kind=kind, namespace=namespace, name=name, uid=str(uuid.uuid4()))
                for kind, namespace, name in resources]
        descriptor = dict(schema_version=1, release_id=release, workflow_run_id='123', expires_at=456,
                          systems=dict(project_id='systems', location='us-central1', cluster='systems'),
                          sandboxes=dict(project_id='sandboxes', location='us-central1', cluster='sandboxes'),
                          resources=[dict(cluster='sandboxes', kind='Namespace', name='fixture', namespace=None, uid='fixture')],
                          network_resources=rows)
        config = dict(preview_host_prefix='pv-r' + release[:12], release_cohort=descriptor)
        record = dict(digest=release, production_test=dict(workflow_run_id='123'))
        self.assertEqual(production.cohort_cleanup_descriptor(record, config), descriptor)
        for field, value in (('cluster', 'systems'), ('namespace', 'protected-tenant'),
                             ('kind', 'Namespace'), ('name', 'inventory-' + 'b' * 12),
                             ('uid', 'not-a-uid')):
            bad = copy.deepcopy(rows)
            bad[0][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                production.validate_network_cleanup_resources(bad, release)
        for bad in ([], rows + [rows[0]], [rows[0], rows[0]], [{**rows[0], 'extra': True}]):
            with self.assertRaises(ValueError):
                production.validate_network_cleanup_resources(bad, release)
        bad = copy.deepcopy(rows[:2])
        bad[1]['uid'] = bad[0]['uid']
        with self.assertRaises(ValueError):
            production.validate_network_cleanup_resources(bad, release)
        with self.assertRaises(ValueError):
            production.validate_network_cleanup_resources(rows, 'b' * 64)

    def test_cohort_settings_preserve_private_identities_and_reject_other_overrides(self):
        private = {'identities': {'preview': {'user': {'password': 'private-fixture'}}},
                   'manager_url': 'https://manager.example', 'preview_host_prefix': 'old'}
        cohort = dict(preview_host_prefix='pv-r' + 'a' * 12, release_cohort={},
                      release_test_services={}, dependency_images={})
        result = production.configuration_payload(json.dumps(private), json.dumps(cohort))
        self.assertEqual(result['identities'], private['identities'])
        self.assertEqual(result['manager_url'], private['manager_url'])
        self.assertEqual(result['preview_host_prefix'], cohort['preview_host_prefix'])
        self.assertEqual(production.configuration_payload(json.dumps(private)), private)
        for field in ('identities', 'manager_url', 'protected_tenant_ids'):
            with self.assertRaisesRegex(ValueError, 'only the four public cohort fields'):
                production.configuration_payload(json.dumps(private), json.dumps({**cohort, field: {}}))

    def test_tenant_setup_uses_service_scope_without_changing_cleanup_descriptor(self):
        release = 'a' * 64
        tenants = ['rt-' + release[:12] + '-' + role for role in ('p', 'e1', 'e2')]
        descriptor = dict(release_id=release, workflow_run_id='123', expires_at=int(time.time()) + 600)
        public = dict(preview_host_prefix='pv-r' + release[:12], release_cohort=descriptor,
                      release_test_services=dict(tenant_ids=tenants), dependency_images={})
        setup = dict(release_id=release, workflow_run_id='123', knowledge={tenant: dict(
            endpoint='https://storage.example', region='test-region', bucket=tenant,
            access_key='fixture-access', secret_key='fixture-secret') for tenant in tenants})
        private = dict(protected_tenant_ids=['stable'])
        result = production.configuration_payload(json.dumps(private), json.dumps(public),
                                                  tenant_setup=json.dumps(setup))
        self.assertEqual(result['release_cohort'], descriptor)
        self.assertEqual(result['tenant_setup'], setup)
        public['release_test_services']['tenant_ids'] = tenants[:-1] + ['foreign']
        with self.assertRaisesRegex(ValueError, 'exactly the enrolled test tenants'):
            production.configuration_payload(json.dumps(private), json.dumps(public),
                                             tenant_setup=json.dumps(setup))

    def cloud_run_fixture(self):
        dependency = dict(project_id='test-project', region='us-central1', service='release-aaaaaaaaaaaa-knowledge',
                          image='docker.io/rustfs/rustfs@sha256:' + 'b' * 64,
                          revision='release-aaaaaaaaaaaa-knowledge-00001-abc')
        service = dict(spec=dict(template=dict(spec=dict(containers=[dict(image=dependency['image'])]))),
                       status=dict(latestReadyRevisionName=dependency['revision'],
                                   conditions=[dict(type='Ready', status='True')],
                                   traffic=[dict(revisionName=dependency['revision'], percent=100)]))
        return dependency, service

    def test_cloud_run_dependency_is_pinned_and_interval_scoped(self):
        dependency, service = self.cloud_run_fixture()
        with mock.patch.object(production.subprocess, 'check_output', side_effect=[json.dumps(service).encode(), b'[]']) as command:
            result = production.cloud_run_evidence(dependency, 'a' * 64, 1000, 1300)
        self.assertEqual(result['logs'], [])
        self.assertEqual(result['verified_revision'], dependency['revision'])
        args = command.call_args_list[-1].args[0]
        query = args[3]
        for value in ['resource.type="cloud_run_revision"', 'resource.labels.project_id="test-project"',
                      'resource.labels.location="us-central1"', 'resource.labels.service_name="' + dependency['service'] + '"',
                      'timestamp>="1970-01-01T00:16:40Z"', 'timestamp<="1970-01-01T00:21:40Z"',
                      'severity>=ERROR', 'starting new instance']:
            self.assertIn(value, query)
        self.assertIn('--limit=201', args)
        self.assertEqual(command.call_args.kwargs['timeout'], 90)

    def test_cloud_run_errors_and_new_instance_events_fail_the_existing_gate(self):
        dependency, service = self.cloud_run_fixture()
        labels = dict(project_id=dependency['project_id'], location=dependency['region'],
                      service_name=dependency['service'], revision_name=dependency['revision'])
        for text in ['Starting new instance. Reason: AUTOSCALING', 'Container terminated by signal 11', 'panic: storage failed']:
            entry = dict(resource=dict(type='cloud_run_revision', labels=labels), timestamp='1970-01-01T00:18:20Z', textPayload=text)
            with self.subTest(text=text), mock.patch.object(production.subprocess, 'check_output', side_effect=[json.dumps(service).encode(), json.dumps([entry]).encode()]):
                result = production.cloud_run_evidence(dependency, 'a' * 64, 1000, 1300)
            self.assertEqual(result['logs'], [entry])
            config = dict(cloud_run_dependencies=[dependency])
            contexts = [(dict(release_id='a' * 64, identity=dict(target='kubernetes-linux-x86_64')), None)]
            with mock.patch.object(production.release_fixture_transport, 'collect', return_value={'logs': []}), \
                 mock.patch.object(production, 'cloud_run_evidence', return_value=result), \
                 mock.patch.object(production, 'immutable_json', return_value={'uri': 'private'}) as saved:
                with self.assertRaisesRegex(ValueError, 'cloud/journal errors or restarts'):
                    production.cloud_evidence(config, contexts, 1000, Path('/tmp'), None, None, 'test')
                self.assertEqual(saved.call_args.args[-1][-1], result)

    def test_cloud_run_changed_image_revision_foreign_logs_and_truncation_fail_closed(self):
        dependency, service = self.cloud_run_fixture()
        changed = copy.deepcopy(service)
        changed['status']['latestReadyRevisionName'] = 'different'
        for response in [changed, {**service, 'spec': {'template': {'spec': {'containers': [{'image': 'wrong'}]}}}}]:
            with mock.patch.object(production.subprocess, 'check_output', return_value=json.dumps(response).encode()):
                self.assertTrue(production.cloud_run_evidence(dependency, 'a' * 64, 1000, 1300)['logs'])
        labels = dict(project_id=dependency['project_id'], location=dependency['region'],
                      service_name=dependency['service'], revision_name=dependency['revision'])
        row = dict(resource=dict(type='cloud_run_revision', labels=labels), timestamp='1970-01-01T00:18:20Z')
        for rows in [[{**row, 'timestamp': '1970-01-01T00:00:00Z'}],
                     [{**row, 'resource': {'type': 'cloud_run_revision', 'labels': {**labels, 'service_name': 'unrelated'}}}],
                     [row] * 201]:
            with mock.patch.object(production.subprocess, 'check_output', side_effect=[json.dumps(service).encode(), json.dumps(rows).encode()]):
                self.assertTrue(production.cloud_run_evidence(dependency, 'a' * 64, 1000, 1300)['logs'])
        with mock.patch.object(production.subprocess, 'check_output', side_effect=production.subprocess.TimeoutExpired('gcloud', 90)):
            self.assertTrue(production.cloud_run_evidence(dependency, 'a' * 64, 1000, 1300)['logs'])

    def test_failed_seed_is_preserved_before_the_temporary_directory_is_removed(self):
        capture = mock.Mock(return_value={'uri': 'gs://test/seed-diagnostics', 'sha256': 'b' * 64})
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            state = directory / 'state.json'
            context = {'identity': {'tenant_id': 'owned-tenant'}, 'digest': 'a' * 64}
            def fail(command, **kwargs):
                output = Path(command[-1])
                output.mkdir()
                production.write_private(output / 'browser-evidence.json', {'observed': {'phase': 'sign-in'}})
                production.write_private(state, {'project_id': 'existing-project'})
                raise production.subprocess.CalledProcessError(1, command)
            with mock.patch.object(production, 'browser_input', return_value={}), \
                 mock.patch.object(production.subprocess, 'run', side_effect=fail), mock.patch('builtins.print') as printed:
                with self.assertRaises(production.subprocess.CalledProcessError):
                    production.browser(directory, context, 'seed', state, capture)
                self.assertEqual(json.loads(printed.call_args.args[0])['evidence']['uri'], 'gs://test/seed-diagnostics')
            capture.assert_called_once_with({'tenant_id': 'owned-tenant', 'mode': 'seed', 'manifest_digest': 'a' * 64,
                'browser': {'observed': {'phase': 'sign-in'}}, 'partial_seed': {'project_id': 'existing-project'}})
        self.assertEqual(capture.call_args.args[0]['partial_seed']['project_id'], 'existing-project')

    def test_fresh_early_enrollment_uses_the_new_sre_lease_after_preview_expires(self):
        now = int(time.time())
        record = dict(digest='a' * 64, status='promoted', production_test=dict(
            workflow_run_id=123, expires_at=now - 10,
            stages={'developer-preview': {'expires_at': now - 10}}))
        updated = copy.deepcopy(record)
        updated['production_test']['expires_at'] = now + 7200
        updated['production_test']['stages']['early-release'] = {'expires_at': now + 7200}
        rollout = types.SimpleNamespace(update_tests=mock.Mock(return_value=updated),
                                        publisher=types.SimpleNamespace(BusyMutation=type('Busy', (Exception,), {})))
        with mock.patch.object(production.time, 'time', return_value=now):
            actual, expires = production.enroll_stage(record, 'early-release', 123, ['two tenants'], rollout, 'storage')
        self.assertIs(actual, updated)
        self.assertEqual(expires, now + 7200)
        self.assertEqual(record['production_test']['expires_at'], now - 10)
        rollout.update_tests.assert_called_once_with(record['digest'],
            {'stage': 'early-release', 'workflow_run_id': 123, 'tenants': ['two tenants']}, 'enroll', 'storage')

    def test_expired_existing_stage_cannot_borrow_another_stage_deadline(self):
        now = int(time.time())
        for stage in ('general-release', 'developer-preview', 'early-release'):
            record = dict(digest='a' * 64, status='promoted', production_test=dict(
                expires_at=now + 7200, stages={stage: {'expires_at': now - 1}}))
            rollout = mock.Mock()
            with self.subTest(stage=stage), mock.patch.object(production.time, 'time', return_value=now):
                with self.assertRaisesRegex(ValueError, 'ownership expired'):
                    production.enroll_stage(record, stage, 123, [], rollout, 'storage')
            rollout.update_tests.assert_not_called()
        record['production_test']['stages'] = {}
        record['production_test']['expires_at'] = now - 1
        record['status'] = 'preview-qualified'
        with self.assertRaisesRegex(ValueError, 'ownership expired'):
            production.enroll_stage(record, 'early-release', 123, [], rollout, 'storage')
        rollout.update_tests.assert_not_called()

    def test_existing_stage_retries_keep_saved_lease_and_old_schema_fallback(self):
        now = int(time.time())
        for saved in ({'expires_at': now + 100}, {'expires_at': now + 100.25}, {}):
            record = dict(digest='a' * 64, status='promoted', production_test=dict(
                expires_at=now + 200, stages={'early-release': saved}))
            rollout = types.SimpleNamespace(update_tests=mock.Mock(return_value=record),
                publisher=types.SimpleNamespace(BusyMutation=type('Busy', (Exception,), {})))
            with mock.patch.object(production.time, 'time', return_value=now):
                _, expires = production.enroll_stage(record, 'early-release', 123, [], rollout, 'storage')
            self.assertEqual(expires, saved.get('expires_at', now + 200))
        record['production_test']['stages']['early-release']['expires_at'] = now - 1
        with self.assertRaisesRegex(ValueError, 'ownership expired'):
            production.enroll_stage(record, 'early-release', 123, [], rollout, 'storage')

    def test_fresh_early_tenants_do_not_inherit_preview_baseline_repair_purpose(self):
        record = {'digest': 'a' * 64, 'baseline_repair': {'entry_digest': 'b' * 64}}
        for stage in ('general-release', 'developer-preview'):
            self.assertEqual(production.enrollment_request(record, stage, '123', 'b' * 64, 456)['purpose'],
                             'baseline_repair')
        for role in ('early-1', 'early-2'):
            with self.subTest(role=role):
                request = production.enrollment_request(record, 'early-release', '123', 'a' * 64, 456)
                self.assertNotIn('purpose', request)
                self.assertEqual(request['candidate_digest'], record['digest'])
                self.assertEqual(request['stage'], 'early-release')
        self.assertNotIn('purpose', production.enrollment_request({'digest': 'a' * 64},
                                                                 'developer-preview', '123', 'b' * 64, 456))

    def test_cohort_baseline_precedes_browser_launch_and_rejects_unhealthy_dependencies(self):
        with tempfile.TemporaryDirectory() as name:
            directory = Path(name)
            error = ValueError('cohort is unhealthy')
            with mock.patch.object(production, 'cohort_cleanup_descriptor', return_value={}), \
                 mock.patch.object(production.release_fixture_kubernetes, 'snapshot_cohort', side_effect=error) as snapshot, \
                 mock.patch.object(production.subprocess, 'Popen') as process:
                with self.assertRaisesRegex(ValueError, 'cohort is unhealthy'):
                    production.qualify_cohort([], {}, 'developer-preview', '123', directory,
                        'evidence', mock.Mock(), mock.Mock(), 'key', mock.Mock(),
                        {'release_cohort': {}, 'dependency_images': {}})
                snapshot.assert_called_once()
                process.assert_not_called()
            for stage, policy, expected in (
                ('developer-preview', {}, 0), ('early-release', {}, 0),
                ('developer-preview', {'required_seconds': 12}, 12),
                ('early-release', {'early_seconds': 34}, 34),
            ):
                with self.subTest(stage=stage, policy=policy), \
                     mock.patch.object(production, 'browser_input', return_value={}), \
                     mock.patch.object(production, 'write_private') as written, \
                     mock.patch.object(production.subprocess, 'Popen', side_effect=RuntimeError('captured launch')):
                    record = dict(policy, production_test={'stages': {stage: {'expires_at': time.time() + 60}}})
                    with self.assertRaisesRegex(RuntimeError, 'captured launch'):
                        production.qualify_cohort([({'identity': {'tenant_id': 'fixture'}}, None)],
                            record, stage, '123', directory, 'evidence', mock.Mock(), mock.Mock(),
                            'key', mock.Mock(), {})
                    self.assertEqual(written.call_args.args[1]['observation_seconds'], expected)

    def test_scoped_dependency_errors_are_preserved_and_stop_qualification(self):
        context = {'identity': {'target': 'kubernetes-linux-x86_64'}}
        healthy = {'logs': [], 'restarts': []}
        unhealthy = {'logs': [{'error': 'cohort error'}], 'restarts': []}
        evidence = []
        with mock.patch.object(production.release_fixture_transport, 'collect', return_value=healthy), \
             mock.patch.object(production.release_fixture_kubernetes, 'collect_cohort', return_value=[unhealthy]) as collect, \
             mock.patch.object(production, 'immutable_json', side_effect=lambda *args: evidence.append(args[-1])):
            with self.assertRaisesRegex(ValueError, 'Unexpected candidate'):
                production.cloud_evidence({'release_cohort': {}, 'dependency_images': {}}, [(context, None)],
                    123, Path('/private/evidence'), mock.Mock(), mock.Mock(), 'prefix', {'started_at': 122})
            self.assertEqual(evidence, [[healthy, unhealthy]])
            self.assertEqual(collect.call_args.args[2], {'started_at': 122})

    def test_private_browser_context_binds_preview_prefix_to_the_enrolled_release(self):
        release = '0123456789ab' + 'a' * 52
        prefix = 'pv-r0123456789ab'
        self.assertEqual(production.cohort_preview_prefix(release), 'pv')
        self.assertEqual(production.cohort_preview_prefix(release, prefix), prefix)
        for invalid in (prefix + '-', 'pv-anything', 'pv-r000000000000'):
            with self.assertRaisesRegex(ValueError, 'enrolled release'):
                production.cohort_preview_prefix(release, invalid)
        context = {'identity': {name: name for name in ('tenant_id', 'installation_id', 'instance_id', 'public_url')},
            'entry': {'targets': {'kubernetes-linux-x86_64': {'components': ['studio']}},
                'components': {'studio': {'version': '1', 'artifacts': {'kubernetes-linux-x86_64': {'sha256': 'b' * 64}}}},
                'feature_flags': {}}, 'user': {}, 'workflow_run_id': '123', 'release_id': release,
            'stage': 'developer-preview', 'digest': 'c' * 64, 'fixture': {}, 'preview_host_prefix': prefix}
        context['identity']['target'] = 'kubernetes-linux-x86_64'
        with tempfile.TemporaryDirectory() as directory:
            result = production.browser_input(Path(directory), context, Path(directory) / 'state.json')
        self.assertEqual(result['preview_host_prefix'], prefix)

    def test_deterministic_retry_identity_and_distinct_fresh_early_tenants(self):
        release = 'a' * 64
        names = [production.tenant_id(release, role) for role in ('preview', 'early-1', 'early-2')]
        self.assertEqual(len(set(names)), 3)
        self.assertTrue(all(len(name) <= 19 for name in names))
        self.assertEqual(names[0], 'rt-' + release[:12] + '-p')
        operation = production.operation_id(release, 123, names[0])
        self.assertEqual(operation, production.operation_id(release, 123, names[0]))
        self.assertNotEqual(operation, production.operation_id(release, 124, names[0]))

    def test_kubernetes_retry_refreshes_candidate_observation_baseline(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory) / 'state.json'
            production.write_private(state, {'preview': {'sandbox_name': 'old'}})
            context = {'identity': {'target': 'kubernetes-linux-x86_64'}}
            with mock.patch.object(production.release_fixture_transport, 'prepare',
                                   return_value={'sandbox_name': 'existing'}) as prepare:
                result = production.prepare_fixture(Path(directory), context, state, time.time() + 60, None)
                self.assertEqual(result, {'sandbox_name': 'existing'})
                prepare.assert_called_once()
                self.assertEqual(json.loads(state.read_bytes())['preview'], result)

    def test_exact_runtime_attestation_rejects_wrong_digest_versions_flags_and_staleness(self):
        entry = {'targets': {'standalone-linux-x86_64': {'components': ['studio']}},
                 'components': {'studio': {'version': '1'}}, 'feature_flags': {'delivery': True}}
        view = {'track': 'developer-preview', 'observed_at': int(time.time()), 'observed': {
            'target': 'standalone-linux-x86_64', 'installed_track': 'developer-preview',
            'manifest_digest': 'a' * 64, 'status': 'ready', 'artifacts': {'studio': '1'},
            'feature_flags': {'delivery': True}}}
        self.assertTrue(production.expected_report(view, 'developer-preview', 'a' * 64, entry))
        for field, value in [('manifest_digest', 'b' * 64), ('artifacts', {'studio': '2'}),
                             ('feature_flags', {'delivery': False}), ('status', 'failed')]:
            changed = copy.deepcopy(view)
            changed['observed'][field] = value
            self.assertFalse(production.expected_report(changed, 'developer-preview', 'a' * 64, entry))
        view['observed_at'] -= 91
        self.assertFalse(production.expected_report(view, 'developer-preview', 'a' * 64, entry))

    def test_protected_installation_must_be_observed_on_general(self):
        manager = mock.Mock()
        config = {'protected_tenant_ids': ['stable-installation']}
        manager.call.return_value = {'track': 'general-release', 'observed': {
            'installed_track': 'general-release', 'manifest_digest': 'a' * 64}}
        self.assertEqual(production.stable_selection(manager, config), {'stable-installation': 'a' * 64})
        manager.call.return_value['observed']['installed_track'] = 'early-release'
        with self.assertRaisesRegex(ValueError, 'general release'):
            production.stable_selection(manager, config)
        self.assertTrue(all(call.args[0] == 'GET' for call in manager.call.call_args_list))

    def test_protected_installation_preserves_actual_general_state_without_normalizing_it(self):
        observed = dict(tenant_id='stable', installed_track='general-release',
            installation_id='installed', instance_id='instance', manifest_digest='a' * 64,
            descriptor_sha256='b' * 64, artifact_digests={'agent': 'c' * 64},
            feature_flags={'enabled': False}, general_release_only=False)
        config = {'protected_tenant_ids': ['stable'], 'protected_standalone': {'stable': {}},
                  'general_entry': {'unrelated_current_catalog': True}}
        config['protected_standalone']['stable'] = {'report_uri': 'existing'}
        with mock.patch.object(production, 'protected_report', return_value=observed):
            before = production.stable_selection(mock.Mock(), config)
        self.assertEqual(before['stable']['manifest_digest'], 'a' * 64)
        self.assertEqual(before['stable']['artifact_digests'], {'agent': 'c' * 64})
        changed = dict(observed, artifact_digests={'agent': 'd' * 64})
        with mock.patch.object(production, 'protected_report', return_value=changed):
            self.assertNotEqual(production.stable_selection(mock.Mock(), config), before)
        with mock.patch.object(production, 'protected_report', return_value=dict(observed, installed_track='developer-preview')):
            with self.assertRaisesRegex(ValueError, 'General installation'):
                production.stable_selection(mock.Mock(), config)

    def test_tenant_only_baseline_initializes_preview_without_general_qualification(self):
        record = dict(digest='a' * 64, source_digest='c' * 64,
            source_entry={'targets': dict.fromkeys(production.TARGETS)},
            entry={'targets': dict.fromkeys(production.TARGETS)},
            baseline_repair={'tenant_only': True, 'entry': {'marker': 'tenant-initial'}, 'entry_digest': 'b' * 64})
        enrolled = dict(record, production_test={'workflow_run_id': 123, 'expires_at': int(time.time()) + 7200})
        rollout = types.SimpleNamespace(PREFIX='gs://private', LIVE='live',
            verify=mock.Mock(return_value={'tracks': {'general-release': {'marker': 'unchanged-live'}}}),
            tracks=types.SimpleNamespace(digest=lambda entry: 'b' * 64 if entry['marker']=='tenant-initial' else 'd' * 64),
            publish=mock.Mock())
        config = {'protected_tenant_ids': ['stable'], 'identities': {'preview': {'owner': {}, 'user': {}}}}
        manager, storage = mock.Mock(), mock.Mock()
        tenant = production.tenant_id(record['digest'], 'preview')
        manager.call.return_value = {'operation_id': production.operation_id(record['digest'], 123, tenant)}
        storage.get.return_value = (b'live', 1)
        with mock.patch.dict(os.environ, {'GITHUB_RUN_ID': '123'}), \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'a'}), \
             mock.patch.object(production, 'enroll_stage', return_value=(enrolled, enrolled['production_test']['expires_at'])) as enroll, \
             mock.patch.object(production, 'provision', side_effect=RuntimeError('stop before provisioning')) as provision:
            with self.assertRaisesRegex(RuntimeError, 'stop before provisioning'):
                production.run_stage(record, 'developer-preview', rollout, storage, None, Path('/private'), config, manager)
        self.assertEqual(enroll.call_args.args[1], 'developer-preview')
        self.assertEqual(provision.call_args.args[2]['initial_track'], 'general-release')
        self.assertEqual(provision.call_args.args[2]['initial_candidate_digest'], 'b' * 64)
        rollout.publish.assert_not_called()
        with self.assertRaisesRegex(ValueError, 'Unsupported release test stage'):
            production.run_stage(record, 'general-release', rollout, storage, None, Path('/private'), config, manager)
        enrollment = production.enrollment_request(record, 'developer-preview', 123, record['source_digest'], 999)
        self.assertNotIn('purpose', enrollment)
        self.assertEqual(enrollment['stage'], 'developer-preview')
        self.assertEqual(enrollment['candidate_digest'], record['source_digest'])

    def test_private_configuration_requires_three_isolated_identities(self):
        config = {'manager_url': 'https://manager.example', 'log_project': 'test-project',
                  'protected_tenant_ids': ['stable-installation'], 'identities': {
                      role: {'owner': {'subject': role}} for role in ('preview', 'early-1', 'early-2')}}
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'config.json'
            production.write_private(path, config)
            with mock.patch.dict(os.environ, {'SYSTEM_RELEASE_TEST_CONFIG_FILE': str(path)}):
                self.assertEqual(production.configuration(), config)
                config['identities']['early-2']['owner']['subject'] = 'preview'
                production.write_private(path, config)
                with self.assertRaisesRegex(ValueError, 'isolated'):
                    production.configuration()
                path.chmod(0o644)
                with self.assertRaisesRegex(ValueError, 'private'):
                    production.configuration()

    def test_cleanup_rejects_protected_identity_before_mutation(self):
        manager = mock.Mock()
        manager.call.return_value = {'track': 'general-release', 'observed': {
            'installed_track': 'general-release', 'manifest_digest': 'a' * 64}}
        record = {'production_test': {'stages': {'early-release': {'tenants': [
            {'tenant_id': 'stable-installation', 'operation_id': 'one'}]}}}}
        with self.assertRaisesRegex(ValueError, 'cleanup forbidden'):
            production.cleanup(record, None, None, None, None,
                               {'protected_tenant_ids': ['stable-installation']}, manager)
        self.assertTrue(all(call.args[0] == 'GET' for call in manager.call.call_args_list))

    def test_smoke_evidence_binds_the_executing_run_and_retry_attempt(self):
        environment = {'GITHUB_WORKFLOW_REF': production.PRODUCER, 'GITHUB_RUN_ID': '456',
                       'GITHUB_RUN_ATTEMPT': '2', 'GITHUB_SHA': 'c' * 40}
        with mock.patch.dict(os.environ, environment, clear=True):
            self.assertEqual(production.workflow_execution(), {
                'run_id': 456, 'run_attempt': 2, 'source_commit': 'c' * 40,
                'url': 'https://github.com/gethamster/oss-system/actions/runs/456'})
        with mock.patch.dict(os.environ, {}, clear=True):
            with self.assertRaisesRegex(ValueError, 'workflow execution'):
                production.workflow_execution()

    def test_nonworkflow_invocation_has_no_remote_effects(self):
        with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(production, 'Manager') as manager:
            with self.assertRaisesRegex(ValueError, 'protected main'):
                production.next_step({}, None, None, None, None)
            manager.assert_not_called()

    def test_journal_errors_and_restarts_cannot_hide_behind_healthy_http(self):
        self.assertTrue(production.unexpected_journal({'PRIORITY': '3', 'MESSAGE': 'service error'}))
        self.assertTrue(production.unexpected_journal({'PRIORITY': '6', 'MESSAGE': 'Scheduled restart job, restart counter is 1.'}))
        self.assertTrue(production.unexpected_journal({'PRIORITY': '6', 'MESSAGE': 'Main process exited, code=killed'}))
        self.assertFalse(production.unexpected_journal({'PRIORITY': '6', 'MESSAGE': 'Started System native studio.'}))

    def test_ready_tenant_retry_does_not_reapply_its_initial_track(self):
        manager = mock.Mock()
        manager.call.return_value = {'state': 'ready', 'operation_id': 'original-operation'}
        result = production.provision(manager, 'release-owned-preview',
                                      {'initial_track': 'general-release'}, time.time() + 5)
        self.assertEqual(result['operation_id'], 'original-operation')
        self.assertEqual(manager.call.call_count, 1)
        self.assertEqual(manager.call.call_args.args[0], 'GET')

    def test_incomplete_provisioning_reuses_the_same_tenant_request(self):
        manager = mock.Mock()
        manager.call.side_effect = [{'state': 'provisioning'}, {'state': 'interrupted'}, {'state': 'ready'}]
        request = {'initial_track': 'general-release', 'initial_candidate_digest': 'a' * 64}
        with mock.patch.object(production.time, 'sleep'):
            production.provision(manager, 'release-owned-preview', request, time.time() + 5)
        mutations = [call for call in manager.call.call_args_list if call.args[0] == 'PUT']
        self.assertEqual(len(mutations), 1)
        self.assertEqual(mutations[0].args, ('PUT', '/v1/tenants/release-owned-preview', request))

    def test_timed_out_put_reconciles_ready_tenant_without_another_put(self):
        manager = mock.Mock()
        ready = {'state': 'ready', 'operation_id': 'original-operation'}
        manager.call.side_effect = [None, production.ManagerTransportUncertain('PUT'), ready]
        request = {'initial_track': 'general-release', 'initial_candidate_digest': 'a' * 64}
        deadline = time.time() + 60
        with mock.patch.object(production.time, 'sleep'):
            self.assertIs(production.provision(manager, 'release-owned-preview', request, deadline), ready)
        self.assertEqual(manager.call.call_args_list, [
            mock.call('GET', '/v1/tenants/release-owned-preview', missing=True, deadline=deadline),
            mock.call('PUT', '/v1/tenants/release-owned-preview', request, deadline=deadline),
            mock.call('GET', '/v1/tenants/release-owned-preview', missing=True, deadline=deadline)])

    def test_uncertain_and_busy_provisioning_reuses_exact_pending_request_and_operation(self):
        manager = mock.Mock()
        ready = {'state': 'ready', 'operation_id': 'original-operation'}
        manager.call.side_effect = [None, production.ManagerTransportUncertain('PUT'),
            {'state': 'provisioning', 'operation_id': 'original-operation'},
            production.ManagerMutationLocked(423, 'PUT'), ready]
        request = {'initial_track': 'general-release', 'identity_owner': {'subject': 'test-owner'},
                   'initial_candidate_digest': 'a' * 64}
        with mock.patch.object(production.time, 'sleep'):
            result = production.provision(manager, 'release-owned-preview', request, time.time() + 60)
        self.assertEqual(result['operation_id'], 'original-operation')
        calls = manager.call.call_args_list
        self.assertEqual([call.args[0] for call in calls], ['GET', 'PUT', 'GET', 'PUT', 'GET'])
        self.assertTrue(all(call.args[1] == '/v1/tenants/release-owned-preview' for call in calls))
        self.assertTrue(all(call.args[2] is request for call in calls if call.args[0] == 'PUT'))

    def test_uncertain_get_never_causes_a_blind_put(self):
        manager = mock.Mock()
        manager.call.side_effect = [production.ManagerTransportUncertain('GET'), {'state': 'ready'}]
        with mock.patch.object(production.time, 'sleep'):
            production.provision(manager, 'release-owned-preview', {}, time.time() + 60)
        self.assertEqual([call.args[0] for call in manager.call.call_args_list], ['GET', 'GET'])

    def test_provision_transport_retry_is_bounded_by_existing_deadline(self):
        manager = mock.Mock()
        clock = [0]
        def call(method, *args, **kwargs):
            if method == 'GET':
                return None
            raise production.ManagerTransportUncertain(method)
        def sleep(seconds):
            clock[0] += seconds
        manager.call.side_effect = call
        with mock.patch.object(production.time, 'time', side_effect=lambda: clock[0]), \
             mock.patch.object(production.time, 'sleep', side_effect=sleep) as delay:
            with self.assertRaisesRegex(RuntimeError, 'provisioning did not complete'):
                production.provision(manager, 'release-owned-preview', {}, 25)
        self.assertEqual(clock[0], 25)
        self.assertEqual(delay.call_args_list, [mock.call(10), mock.call(10), mock.call(5)])
        self.assertEqual(sum(call.args[0] == 'PUT' for call in manager.call.call_args_list), 3)

    def test_provision_failure_and_authorization_responses_do_not_retry(self):
        for status in (400, 401, 403, 409, 423, 502):
            with self.subTest(status=status):
                manager = mock.Mock()
                manager.call.side_effect = [None, production.ManagerError(status, 'PUT')]
                with mock.patch.object(production.time, 'sleep') as sleep:
                    with self.assertRaises(production.ManagerError) as failure:
                        production.provision(manager, 'release-owned-preview', {}, time.time() + 60)
                self.assertEqual(failure.exception.status, status)
                self.assertEqual(manager.call.call_count, 2)
                sleep.assert_not_called()

    def test_provision_does_not_start_put_if_reconciliation_consumes_deadline(self):
        manager = mock.Mock()
        clock = [0]
        def get(*args, **kwargs):
            clock[0] = 60
            return {'state': 'provisioning'}
        manager.call.side_effect = get
        with mock.patch.object(production.time, 'time', side_effect=lambda: clock[0]), \
             mock.patch.object(production.time, 'sleep') as sleep:
            with self.assertRaisesRegex(RuntimeError, 'provisioning did not complete'):
                production.provision(manager, 'release-owned-preview', {}, 60)
        manager.call.assert_called_once_with('GET', '/v1/tenants/release-owned-preview', missing=True, deadline=60)
        sleep.assert_not_called()

    def test_cleanup_deduplicates_baseline_and_preview_ownership(self):
        release = 'a' * 64
        preview = {'tenant_id': 'release-owned-preview', 'operation_id': 'create-preview'}
        early = [{'tenant_id': 'release-owned-early-' + str(i), 'operation_id': 'create-early-' + str(i)}
                 for i in (1, 2)]
        record = {'digest': release, 'production_test': {'workflow_run_id': 123, 'stages': {
            'general-release': {'tenants': [preview]}, 'developer-preview': {'tenants': [preview]},
            'early-release': {'tenants': early}}}}
        operations = {tenant['tenant_id']: tenant['operation_id'] for tenant in [preview, *early]}
        def call(method, path, body=None):
            tenant = path.split('/')[3]
            if method == 'DELETE':
                return {'state': 'deleted', 'operation_id': 'delete-' + tenant}
            if path.endswith('/deletion'):
                return {'tenant_id': tenant, 'deleted': True}
            return {'enrollment': {'release_id': release}, 'operation_id': operations[tenant]}
        manager = mock.Mock()
        manager.call.side_effect = call
        class BusyMutation(RuntimeError):
            pass
        rollout = types.SimpleNamespace(PREFIX='gs://test-artifacts',
            publisher=types.SimpleNamespace(BusyMutation=BusyMutation),
            tracks=types.SimpleNamespace(encoded=lambda value: json.dumps(value).encode()),
            release=types.SimpleNamespace(sign=mock.Mock()), complete_cleanup=mock.Mock(return_value={'status': 'release_complete'}))
        with tempfile.TemporaryDirectory() as directory, mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}):
            production.cleanup(record, rollout, mock.Mock(), None, Path(directory),
                               {'protected_tenant_ids': ['stable']}, manager)
            receipt = json.loads((Path(directory) / 'cleanup.json').read_bytes())
        self.assertEqual(len(receipt['tenants']), 3)
        self.assertEqual(sum(call.args[0] == 'DELETE' for call in manager.call.call_args_list), 0)

    def test_protected_report_binds_generation_identity_and_freshness(self):
        config = {'report_uri': 'gs://private-state/runtime-status/stable/current.json',
                  'project': 'private-project', 'instance_id': '123', 'installation_id': 'installation'}
        report = {'schema_version': 1, 'instance_id': '123', 'installation_id': 'installation',
                  'quiesced': False, 'health': {'studio': True}}
        raw = json.dumps(report).encode()
        stamp = production.datetime.datetime.now(production.datetime.timezone.utc).isoformat()
        metadata = json.dumps({'updated': stamp, 'size': str(len(raw)), 'generation': '99'})
        with mock.patch.object(production.subprocess, 'check_output', side_effect=[metadata, raw]) as external:
            self.assertEqual(production.protected_report(config), report)
        self.assertIn(config['report_uri'] + '#99', external.call_args.args[0])
        stale = production.datetime.datetime.fromtimestamp(time.time() - 91, production.datetime.timezone.utc).isoformat()
        with mock.patch.object(production.subprocess, 'check_output', return_value=json.dumps(
                {'updated': stale, 'size': str(len(raw)), 'generation': '99'})):
            with self.assertRaisesRegex(ValueError, 'stale'):
                production.protected_report(config)
        changed = json.dumps(dict(report, instance_id='foreign')).encode()
        with mock.patch.object(production.subprocess, 'check_output', side_effect=[json.dumps(
                {'updated': stamp, 'size': str(len(changed)), 'generation': '100'}), changed]):
            with self.assertRaisesRegex(ValueError, 'identity'):
                production.protected_report(config)


class CohortCleanupTests(unittest.TestCase):
    def setUp(self):
        self.digest = 'a' * 64
        self.tenants = [{'tenant_id': 'release-preview', 'operation_id': 'preview-op'},
                        {'tenant_id': 'release-early-1', 'operation_id': 'early-op-1'},
                        {'tenant_id': 'release-early-2', 'operation_id': 'early-op-2'}]
        self.record = {'digest': self.digest, 'production_test': {'workflow_run_id': 123,
            'stages': {'developer-preview': {'tenants': self.tenants[:1]},
                       'early-release': {'tenants': self.tenants[1:]}}}}
        self.descriptor = {'schema_version': 1, 'release_id': self.digest, 'workflow_run_id': '123',
            'expires_at': 100, 'systems': {'project_id': 'systems', 'location': 'zone', 'cluster': 'systems'},
            'sandboxes': {'project_id': 'sandboxes', 'location': 'zone', 'cluster': 'sandboxes'},
            'resources': [{'cluster': 'systems', 'kind': 'Namespace', 'name': 'release-cohort',
                           'namespace': None, 'uid': 'resource-uid'}]}
        self.config = {'protected_tenant_ids': ['stable'], 'preview_host_prefix': 'pv-r' + self.digest[:12],
                       'release_cohort': self.descriptor}
        self.events = []
        self.rollout = types.SimpleNamespace(__file__='/tools/scripts/track_rollout.py', PREFIX='gs://test-artifacts',
            publisher=types.SimpleNamespace(BusyMutation=RuntimeError),
            tracks=types.SimpleNamespace(encoded=lambda value: json.dumps(value).encode()),
            release=types.SimpleNamespace(sign=mock.Mock()),
            complete_cleanup=mock.Mock(return_value={'status': 'release_complete'}))
        self.manager = mock.Mock()
        self.manager.call.side_effect = self.call

    def call(self, method, path, body=None):
        self.events.append((method, path))
        tenant = path.split('/')[3]
        operation = next(row['operation_id'] for row in self.tenants if row['tenant_id'] == tenant)
        if method == 'DELETE':
            return {'state': 'deleted', 'operation_id': 'delete-' + tenant}
        if path.endswith('/deletion'):
            return {'tenant_id': tenant, 'deleted': True}
        return {'enrollment': {'release_id': self.digest}, 'operation_id': operation}

    def command(self, arguments, **kwargs):
        self.events.append(('cohort', arguments))
        self.assertEqual(arguments[1:4], ['/tools/sandbox-runtime/release_cohort.py', 'cleanup', '--config'])
        path = Path(arguments[4])
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertEqual(json.loads(path.read_bytes()), self.descriptor)
        return types.SimpleNamespace(returncode=0, stderr='', stdout=json.dumps({
            'cleaned': True, 'release_id': self.digest, 'workflow_run_id': '123', 'evidence': []}))

    def test_cohort_cleanup_follows_verified_absence_without_signing(self):
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run', side_effect=self.command):
            result = production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                                        self.config, self.manager)
            receipt = json.loads((Path(temporary) / 'cleanup.json').read_bytes())
            evidence = json.loads((Path(temporary) / (receipt['evidence']['sha256'] + '.json')).read_bytes())
        self.assertEqual(result['status'], 'release_complete')
        cohort_index = next(i for i, event in enumerate(self.events) if event[0] == 'cohort')
        self.assertEqual(sum(event[0] == 'GET' and event[1].endswith('/deletion')
                             for event in self.events[:cohort_index]), 3)
        self.assertEqual(evidence['release_cohort']['receipt']['release_id'], self.digest)
        self.rollout.release.sign.assert_not_called()
        self.assertTrue(all(row['deletion_operation_id'] is None for row in receipt['tenants']))
        self.assertEqual(len(evidence['deletion_verifications']), 3)
        self.assertEqual(self.events[0], ('GET', '/v1/tenants/release-preview/deletion'))
        self.assertEqual(len(self.rollout.complete_cleanup.call_args.args), 3)
        self.assertEqual(self.rollout.complete_cleanup.call_args.args[1].name, 'cleanup.json')

    def test_tenant_only_baseline_cleanup_uses_stable_snapshot_without_repair_attestation(self):
        import release_baseline_repair as baseline
        record = dict(self.record, status='cleanup_required', baseline_repair={'tenant_only': True, 'status': 'qualifying'})
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'unchanged'}) as stable, \
             mock.patch.object(baseline, 'protected_state', side_effect=AssertionError('no General repair gate')), \
             mock.patch.object(production.subprocess, 'run', side_effect=self.command):
            result = production.cleanup(record, self.rollout, mock.Mock(), None, Path(temporary), self.config, self.manager)
        self.assertEqual(result['status'], 'release_complete')
        self.assertEqual(stable.call_count, 2)
        self.rollout.release.sign.assert_not_called()

    def test_already_absent_tenants_never_call_a_failing_delete_or_kms(self):
        original = self.call
        def lookup(method, path, body=None):
            if method == 'DELETE':
                raise production.ManagerError(503, method)
            return original(method, path, body)
        self.manager.call.side_effect = lookup
        self.rollout.release.sign.side_effect = RuntimeError('KMS unavailable')
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run', side_effect=self.command):
            result = production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary), self.config, self.manager)
        self.assertEqual(result['status'], 'release_complete')
        self.assertFalse(any(event[0] == 'DELETE' for event in self.events))
        self.rollout.release.sign.assert_not_called()

    def test_present_tenant_still_deletes_and_verifies_actual_absence(self):
        original = self.call
        absent = set()
        def lookup(method, path, body=None):
            tenant = path.split('/')[3]
            if method == 'DELETE':
                absent.add(tenant)
            if path.endswith('/deletion') and tenant not in absent:
                self.events.append((method, path))
                return {'tenant_id': tenant, 'deleted': False}
            return original(method, path, body)
        self.manager.call.side_effect = lookup
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run', side_effect=self.command):
            production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary), self.config, self.manager)
            receipt = json.loads((Path(temporary) / 'cleanup.json').read_bytes())
        self.assertEqual(len(absent), 3)
        self.assertTrue(all(row['deletion_operation_id'] == 'delete-' + row['tenant_id'] for row in receipt['tenants']))
        self.assertEqual(self.events[:4], [('GET', '/v1/tenants/release-preview/deletion'),
            ('GET', '/v1/tenants/release-preview/release-test'), ('DELETE', '/v1/tenants/release-preview/release-test'),
            ('GET', '/v1/tenants/release-preview/deletion')])

    def test_incomplete_deletion_conflicts_resume_the_owned_delete(self):
        original = self.call
        attempts = {}
        absent = set()
        def lookup(method, path, body=None):
            tenant = path.split('/')[3]
            if path.endswith('/deletion') and tenant not in absent:
                raise production.ManagerError(409, method)
            if method == 'DELETE':
                attempts[tenant] = attempts.get(tenant, 0) + 1
                if attempts[tenant] == 1:
                    raise production.ManagerError(409, method)
                absent.add(tenant)
            return original(method, path, body)
        self.manager.call.side_effect = lookup
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.time, 'sleep'), \
             mock.patch.object(production.subprocess, 'run', side_effect=self.command):
            production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                               self.config, self.manager)
        self.assertEqual(attempts, {row['tenant_id']: 2 for row in self.tenants})
        self.assertEqual(len(absent), 3)
        self.rollout.complete_cleanup.assert_called_once()

    def terminal_records(self, identifier):
        operation = 'delete-' + identifier
        return ({'tenant_id': identifier, 'state': 'deleted', 'route_enabled': False,
                 'operation_id': operation},
                {'tenant_id': identifier, 'operation_id': operation, 'desired': 'absent',
                 'status': 'deleted', 'resume_required': False})

    def test_deleted_cohort_retry_uses_terminal_owner_records_and_keeps_proof(self):
        original = self.call
        def lookup(method, path, body=None):
            identifier = path.split('/')[3]
            if path.endswith('/deletion'):
                raise production.ManagerError(503, method)
            if path.startswith('/v1/operations/'):
                return self.terminal_records(identifier.removeprefix('delete-'))[1]
            if not path.endswith('/release-test'):
                return self.terminal_records(identifier)[0]
            if method == 'DELETE':
                self.fail('A terminal owned deletion must not be submitted again')
            return original(method, path, body)
        self.manager.call.side_effect = lookup
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run', side_effect=self.command):
            production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                               self.config, self.manager)
            receipt = json.loads((Path(temporary) / 'cleanup.json').read_bytes())
            evidence = json.loads((Path(temporary) / (receipt['evidence']['sha256'] + '.json')).read_bytes())
        for tenant, proof in zip(receipt['tenants'], evidence['deletion_verifications']):
            self.assertEqual(tenant['deletion_operation_id'], 'delete-' + tenant['tenant_id'])
            self.assertEqual(proof['terminal_deletion']['tenant']['state'], 'deleted')
            self.assertEqual(proof['terminal_deletion']['operation']['status'], 'deleted')

    def test_terminal_deletion_fallback_rejects_wrong_or_unfinished_records(self):
        for target, change in [('tenant', {'tenant_id': 'foreign'}),
                               ('tenant', {'state': 'destroying'}),
                               ('tenant', {'route_enabled': True}),
                               ('tenant', {'operation_id': '../foreign'}),
                               ('operation', {'tenant_id': 'foreign'}),
                               ('operation', {'operation_id': 'other'}),
                               ('operation', {'desired': 'present'}),
                               ('operation', {'status': 'failed'}),
                               ('operation', {'resume_required': True})]:
            tenant, operation = self.terminal_records('release-preview')
            (tenant if target == 'tenant' else operation).update(change)
            def lookup(method, path):
                if path.endswith('/deletion'):
                    raise production.ManagerError(503, method)
                return operation if path.startswith('/v1/operations/') else tenant
            with self.subTest(target=target, change=change):
                with self.assertRaises(ValueError):
                    production.deletion_verification(types.SimpleNamespace(call=lookup), 'release-preview')

    def test_deletion_authorization_and_unknown_failures_are_not_hidden(self):
        for status in (401, 403, 500):
            manager = mock.Mock()
            manager.call.side_effect = production.ManagerError(status, 'GET')
            with self.subTest(status=status), self.assertRaises(production.ManagerError):
                production.deletion_verification(manager, 'release-preview')
            manager.call.assert_called_once()

    def test_uncertain_delete_failure_does_not_repeat_the_mutation(self):
        original = self.call
        def lookup(method, path, body=None):
            if method == 'DELETE':
                raise production.ManagerError(503, method)
            if path.endswith('/deletion'):
                return {'tenant_id': path.split('/')[3], 'deleted': False}
            return original(method, path, body)
        self.manager.call.side_effect = lookup
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.time, 'sleep') as sleep, \
             mock.patch.object(production.subprocess, 'run') as command:
            with self.assertRaises(production.ManagerError):
                production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                                   self.config, self.manager)
        sleep.assert_not_called()
        command.assert_not_called()
        self.assertEqual(sum(c.args[0] == 'DELETE' for c in self.manager.call.call_args_list), 1)

    def test_terminal_deletion_still_requires_release_enrollment_ownership(self):
        tenant, operation = self.terminal_records('release-preview')
        def lookup(method, path, body=None):
            if path.endswith('/deletion'):
                raise production.ManagerError(503, method)
            if path.startswith('/v1/operations/'):
                return operation
            if path.endswith('/release-test'):
                return {'enrollment': {'release_id': 'foreign'}, 'operation_id': 'preview-op'}
            return tenant
        self.manager.call.side_effect = lookup
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run') as command:
            with self.assertRaisesRegex(ValueError, 'owner mismatch'):
                production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                                   self.config, self.manager)
        command.assert_not_called()
        self.rollout.complete_cleanup.assert_not_called()

    def test_verified_absence_does_not_bypass_owner_checks(self):
        original = self.call
        self.manager.call.side_effect = lambda method, path, body=None: (
            {'enrollment': {'release_id': 'b' * 64}, 'operation_id': 'foreign'}
            if path.endswith('/release-test') else original(method, path, body))
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run') as command:
            with self.assertRaisesRegex(ValueError, 'owner mismatch'):
                production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary), self.config, self.manager)
        command.assert_not_called()
        self.rollout.complete_cleanup.assert_not_called()

    def test_unverified_tenant_deletion_prevents_cohort_cleanup(self):
        original = self.call
        self.manager.call.side_effect = lambda method, path, body=None: (
            {'tenant_id': path.split('/')[3], 'deleted': False} if path.endswith('/deletion')
            else original(method, path, body))
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run') as command:
            with self.assertRaisesRegex(ValueError, 'not verified'):
                production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                                   self.config, self.manager)
        command.assert_not_called()
        self.rollout.complete_cleanup.assert_not_called()

    def test_failed_or_mismatched_cohort_cleanup_never_completes_release(self):
        for result in (types.SimpleNamespace(returncode=1, stdout='', stderr='owner mismatch'),
                       types.SimpleNamespace(returncode=0, stderr='', stdout=json.dumps({
                           'cleaned': True, 'release_id': 'c' * 64, 'workflow_run_id': '123'}))):
            with self.subTest(result=result), tempfile.TemporaryDirectory() as temporary, \
                 mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
                 mock.patch.object(production.subprocess, 'run', return_value=result):
                with self.assertRaises(ValueError):
                    production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                                       self.config, self.manager)
                self.assertTrue((Path(temporary) / 'cohort-cleanup-command.json').exists())
            self.rollout.complete_cleanup.assert_not_called()
            self.rollout.release.sign.assert_not_called()

    def test_descriptor_pairing_release_and_run_fail_before_any_mutation(self):
        for config in ({'preview_host_prefix': self.config['preview_host_prefix']},
                       dict(self.config, release_cohort=dict(self.descriptor, release_id='b' * 64)),
                       dict(self.config, release_cohort=dict(self.descriptor, workflow_run_id='999')),
                       dict(self.config, preview_host_prefix='pv')):
            with self.subTest(config=config), self.assertRaises(ValueError):
                production.cleanup(self.record, self.rollout, mock.Mock(), None, Path('/unused'),
                                   config, self.manager)
        self.manager.call.assert_not_called()

    def test_cleanup_timeout_preserves_diagnostics_without_signing_completion(self):
        error = production.subprocess.TimeoutExpired(['cohort-cleanup'], 300, output=b'partial', stderr=b'timed out')
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production, 'stable_selection', return_value={'stable': 'b' * 64}), \
             mock.patch.object(production.subprocess, 'run', side_effect=error):
            with self.assertRaisesRegex(ValueError, 'cohort cleanup failed'):
                production.cleanup(self.record, self.rollout, mock.Mock(), None, Path(temporary),
                                   self.config, self.manager)
            evidence = json.loads((Path(temporary) / 'cohort-cleanup-command.json').read_bytes())
        self.assertTrue(evidence['timed_out'])
        self.assertEqual(evidence['stdout'], 'partial')
        self.rollout.complete_cleanup.assert_not_called()
        self.rollout.release.sign.assert_not_called()

    def enrollment_config(self):
        expires = int(time.time()) + 600
        self.record['production_test']['expires_at'] = expires
        self.descriptor['expires_at'] = expires
        self.config['release_test_services'] = {'release_id': self.digest, 'workflow_run_id': '123',
            'expires_at': expires, 'preview_host_prefix': self.config['preview_host_prefix'],
            'private_ca_pem': 'public certificate'}
        return [(dict(identity=tenant, stage='early-release'), None) for tenant in self.tenants[1:]]

    def test_preview_enrollment_uses_minimal_descriptor_after_all_stage_tenants_ready(self):
        contexts = self.enrollment_config()
        def enroll(arguments, **kwargs):
            self.assertEqual(arguments[1:4], ['/tools/sandbox-runtime/release_cohort.py', 'enroll-preview', '--config'])
            self.assertLessEqual(kwargs['timeout'], 300)
            payload = json.loads(Path(arguments[4]).read_bytes())
            self.assertEqual(payload, {'cohort': self.descriptor, 'services': self.config['release_test_services']})
            return types.SimpleNamespace(returncode=0, stderr='', stdout=json.dumps({
                'tenants': [row['tenant_id'] for row in self.tenants]}))
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production.subprocess, 'run', side_effect=enroll) as command:
            result = production.refresh_cohort_preview(self.record, self.config, contexts,
                self.rollout, mock.Mock(), Path(temporary))
            evidence = json.loads((Path(temporary) / 'cohort-enroll-preview-command.json').read_bytes())
        command.assert_called_once()
        self.assertEqual(result['receipt']['tenants'], [row['tenant_id'] for row in self.tenants])
        self.assertEqual(len(evidence['config_sha256']), 64)

    def test_preview_refresh_uses_current_stage_lease_when_old_aggregate_expired(self):
        contexts = self.enrollment_config()
        now = int(time.time())
        self.record['production_test']['stages']['early-release']['expires_at'] = now + 300
        self.record['production_test']['expires_at'] = now - 1
        with tempfile.TemporaryDirectory() as temporary, \
             mock.patch.object(production.subprocess, 'run', return_value=types.SimpleNamespace(
                 returncode=0, stderr='', stdout=json.dumps({'tenants': [row['tenant_id'] for row in self.tenants]}))) as command:
            production.refresh_cohort_preview(self.record, self.config, contexts,
                                              self.rollout, mock.Mock(), Path(temporary))
        self.assertGreater(command.call_args.kwargs['timeout'], 0)
        self.assertLessEqual(command.call_args.kwargs['timeout'], 300)

    def test_preview_enrollment_requires_every_expected_tenant_and_no_unenrolled_tenant(self):
        contexts = self.enrollment_config()
        for tenants in ([self.tenants[0]['tenant_id']], [row['tenant_id'] for row in self.tenants] + ['foreign']):
            with self.subTest(tenants=tenants), tempfile.TemporaryDirectory() as temporary, \
                 mock.patch.object(production.subprocess, 'run', return_value=types.SimpleNamespace(
                     returncode=0, stderr='', stdout=json.dumps({'tenants': tenants}))):
                with self.assertRaisesRegex(ValueError, 'expected tenants'):
                    production.refresh_cohort_preview(self.record, self.config, contexts,
                        self.rollout, mock.Mock(), Path(temporary))

    def test_preview_enrollment_rejects_wrong_or_expired_service_identity_before_effects(self):
        contexts = self.enrollment_config()
        for patch in ({'workflow_run_id': '999'}, {'release_id': 'b' * 64}, {'expires_at': 100},
                      {'preview_host_prefix': 'pv-r' + 'b' * 12}):
            with self.subTest(patch=patch), mock.patch.object(production.subprocess, 'run') as command:
                config = dict(self.config, release_test_services=dict(self.config['release_test_services'], **patch))
                with self.assertRaises(ValueError):
                    production.refresh_cohort_preview(self.record, config, contexts,
                        self.rollout, mock.Mock(), Path('/unused'))
                command.assert_not_called()

    def test_ordinary_tenants_do_not_run_a_cohort_refresh(self):
        with mock.patch.object(production.subprocess, 'run') as command:
            self.assertIsNone(production.refresh_cohort_preview(self.record, {}, [],
                self.rollout, mock.Mock(), Path('/unused')))
        command.assert_not_called()


class MutationRetryTests(unittest.TestCase):
    class BusyMutation(RuntimeError):
        pass

    def setUp(self):
        self.rollout = types.SimpleNamespace(publisher=types.SimpleNamespace(BusyMutation=self.BusyMutation))
        self.clock = 0
        self.delays = []

    def sleep(self, seconds):
        self.delays.append(seconds)
        self.clock += seconds

    def test_busy_fence_resumes_exact_operation_without_repeating_surrounding_work(self):
        operation = mock.Mock(side_effect=[self.BusyMutation('held'), self.BusyMutation('held'), {'status': 'saved'}])
        with mock.patch.object(production.time, 'monotonic', side_effect=lambda: self.clock), \
             mock.patch.object(production.time, 'sleep', side_effect=self.sleep):
            result = production.retry_mutation(self.rollout, operation, 'same-digest', candidate='same-input')
        self.assertEqual(result, {'status': 'saved'})
        self.assertEqual(operation.call_args_list, [mock.call('same-digest', candidate='same-input')] * 3)
        self.assertEqual(self.delays, [3, 3])

    def test_busy_fence_stops_at_120_seconds_without_removing_a_lock(self):
        operation = mock.Mock(side_effect=self.BusyMutation('still held'))
        with mock.patch.object(production.time, 'monotonic', side_effect=lambda: self.clock), \
             mock.patch.object(production.time, 'sleep', side_effect=self.sleep):
            with self.assertRaisesRegex(self.BusyMutation, 'still held'):
                production.retry_mutation(self.rollout, operation)
        self.assertEqual(self.clock, 120)
        self.assertEqual(operation.call_count, 40)
        self.assertTrue(all(0 < delay <= 3 for delay in self.delays))

    def test_unknown_or_failed_mutation_never_retries(self):
        for error in (RuntimeError('uncertain write'), ValueError('failed gate'), TimeoutError('unknown outcome')):
            with self.subTest(error=error):
                operation = mock.Mock(side_effect=error)
                with mock.patch.object(production.time, 'sleep') as sleep:
                    with self.assertRaises(type(error)) as raised:
                        production.retry_mutation(self.rollout, operation)
                self.assertIs(raised.exception, error)
                operation.assert_called_once_with()
                sleep.assert_not_called()

    def test_baseline_proof_retries_only_fenced_write_not_attestation_or_signing(self):
        import release_baseline_repair as baseline
        record = {'digest': 'a' * 64, 'production_test': {'workflow_run_id': 123},
                  'baseline_repair': {'entry_digest': 'b' * 64}}
        rollout = types.SimpleNamespace(publisher=self.rollout.publisher, PREFIX='gs://test-artifacts',
            tracks=types.SimpleNamespace(encoded=lambda value: json.dumps(value).encode()),
            track_baseline=types.SimpleNamespace(validate_proof=lambda value:value),
            release=types.SimpleNamespace(sign=mock.Mock()),
            baseline_proof=mock.Mock(side_effect=[self.BusyMutation('held'), record]))
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(baseline, 'protected_state', return_value={'installed_track':'general-release'}) as inspect, \
             mock.patch.object(production, 'immutable_json', return_value={'uri':'gs://test-artifacts/proof','sha256':'c'*64}) as evidence, \
             mock.patch.object(production.time, 'sleep'):
            result = baseline.attest(record, 'before', {}, Path(directory), rollout, mock.Mock(), 'key')
        self.assertIs(result, record)
        inspect.assert_called_once()
        evidence.assert_called_once()
        rollout.release.sign.assert_called_once()
        self.assertEqual(rollout.baseline_proof.call_count, 2)
        self.assertEqual(rollout.baseline_proof.call_args_list[0], rollout.baseline_proof.call_args_list[1])


class BaselineCleanupTests(unittest.TestCase):
    def test_expired_baseline_observes_then_uses_existing_cleanup_without_publication(self):
        import release_baseline_repair as baseline
        original = {'digest': 'a' * 64, 'status': 'baseline_pending',
                    'baseline_repair': {'status': 'qualifying'}}
        expired = dict(original, status='cleanup_required')
        closed = dict(original, status='failed_cleaned')
        rollout = types.SimpleNamespace(observe=mock.Mock(return_value=expired),
            publisher=types.SimpleNamespace(BusyMutation=type('Busy', (Exception,), {})), publish=mock.Mock())
        config, manager, storage, directory = {}, object(), object(), Path('/private/evidence')
        with mock.patch.object(production, 'configuration', return_value=config), \
             mock.patch.object(production, 'Manager', return_value=manager), \
             mock.patch.object(production, 'cleanup', return_value=closed) as cleanup, \
             mock.patch.object(production, 'run_stage') as stage, mock.patch.object(baseline, 'attest') as attest:
            self.assertIs(baseline.execute(original, 'envelope', rollout, storage, 'key', directory, 'tools'), closed)
        rollout.observe.assert_called_once_with(original['digest'], storage)
        cleanup.assert_called_once_with(expired, rollout, storage, 'key', directory, config, manager)
        stage.assert_not_called()
        attest.assert_not_called()
        rollout.publish.assert_not_called()

    def test_already_cleaned_baseline_returns_without_new_authentication_or_mutation(self):
        import release_baseline_repair as baseline
        closed = {'digest': 'a' * 64, 'status': 'failed_cleaned'}
        rollout = mock.Mock()
        with mock.patch.object(production, 'configuration') as config:
            self.assertIs(baseline.execute(closed, None, rollout, None, None, None, None), closed)
        config.assert_not_called()
        rollout.observe.assert_not_called()
        rollout.publish.assert_not_called()

    def test_failed_expiry_observation_cannot_publish_or_claim_cleanup(self):
        import release_baseline_repair as baseline
        record = {'digest': 'a' * 64, 'status': 'baseline_pending'}
        rollout = types.SimpleNamespace(observe=mock.Mock(side_effect=RuntimeError('unverified observation')),
            publisher=types.SimpleNamespace(BusyMutation=type('Busy', (Exception,), {})), publish=mock.Mock())
        with mock.patch.object(production, 'configuration', return_value={}), \
             mock.patch.object(production, 'Manager'), mock.patch.object(production, 'cleanup') as cleanup:
            with self.assertRaisesRegex(RuntimeError, 'unverified observation'):
                baseline.execute(record, None, rollout, None, None, None, None)
        cleanup.assert_not_called()
        rollout.publish.assert_not_called()


class ManagerLockRetryTests(unittest.TestCase):
    def setUp(self):
        self.manager = production.Manager({'manager_url': 'https://manager.example'})
        self.clock = 0
        self.delays = []

    def sleep(self, seconds):
        self.delays.append(seconds)
        self.clock += seconds

    def error(self, status=423, payload=None):
        value = payload if payload is not None else {'success': False, 'error': {'code':'mutation_locked','retryable':True}}
        body = value if isinstance(value, bytes) else json.dumps(value).encode()
        return production.urllib.error.HTTPError('https://manager.example/v1/tenants/test',status,'busy',{},io.BytesIO(body))

    def success(self):
        response = mock.MagicMock()
        response.status = 202
        response.read.return_value = b'{"success":true,"data":{"operation_id":"same-operation"}}'
        response.__enter__.return_value = response
        return response

    def test_confirmed_423_retries_identical_request_with_one_token(self):
        with mock.patch.object(production.subprocess,'check_output',return_value='fixture-token') as token, \
             mock.patch.object(production.urllib.request,'urlopen',side_effect=[self.error(),self.error(),self.success()]) as request, \
             mock.patch.object(production.time,'monotonic',side_effect=lambda:self.clock), \
             mock.patch.object(production.time,'sleep',side_effect=self.sleep):
            result=self.manager.call('PUT','/v1/tenants/test',{'initial_track':'general-release'})
        self.assertEqual(result,{'operation_id':'same-operation'})
        token.assert_called_once()
        requests=[call.args[0] for call in request.call_args_list]
        self.assertTrue(all(value is requests[0] for value in requests))
        self.assertEqual(json.loads(requests[0].data),{'initial_track':'general-release'})
        self.assertEqual(self.delays,[3,3])

    def test_rate_limited_reads_retry_with_one_token(self):
        with mock.patch.object(production.subprocess, 'check_output', return_value='fixture-token') as token, \
             mock.patch.object(production.urllib.request, 'urlopen', side_effect=[self.error(429), self.success()]) as request, \
             mock.patch.object(production.time, 'monotonic', side_effect=lambda: self.clock), \
             mock.patch.object(production.time, 'sleep', side_effect=self.sleep):
            self.assertEqual(self.manager.call('GET', '/v1/tenants/test/runtime'), {'operation_id': 'same-operation'})
        self.assertEqual(self.delays, [3])
        token.assert_called_once()
        self.assertIs(request.call_args_list[0].args[0], request.call_args_list[1].args[0])

    def test_rate_limited_mutations_do_not_retry(self):
        for method in ('PUT', 'POST', 'DELETE'):
            with self.subTest(method=method), \
                 mock.patch.object(production.subprocess, 'check_output', return_value='fixture-token'), \
                 mock.patch.object(production.urllib.request, 'urlopen', side_effect=self.error(429)) as request, \
                 mock.patch.object(production.time, 'sleep') as sleep:
                with self.assertRaises(production.ManagerError):
                    self.manager.call(method, '/v1/tenants/test', {})
                request.assert_called_once()
                sleep.assert_not_called()

    def test_423_retry_expires_without_another_request_at_deadline(self):
        def busy(*args,**kwargs):
            raise self.error()
        with mock.patch.object(production.subprocess,'check_output',return_value='fixture-token'), \
             mock.patch.object(production.urllib.request,'urlopen',side_effect=busy) as request, \
             mock.patch.object(production.time,'monotonic',side_effect=lambda:self.clock), \
             mock.patch.object(production.time,'sleep',side_effect=self.sleep):
            with self.assertRaises(production.ManagerError) as failure:
                self.manager.call('DELETE','/v1/tenants/test/release-test',{'release_id':'same-release'})
        self.assertEqual(failure.exception.status,423)
        self.assertEqual(self.clock,120)
        self.assertEqual(request.call_count,40)

    def test_inner_lock_wait_cannot_send_after_outer_provisioning_deadline(self):
        with mock.patch.object(production.subprocess, 'check_output', return_value='fixture-token'), \
             mock.patch.object(production.urllib.request, 'urlopen', side_effect=lambda *args, **kwargs: (_ for _ in ()).throw(self.error())) as request, \
             mock.patch.object(production.time, 'monotonic', side_effect=lambda: self.clock), \
             mock.patch.object(production.time, 'time', side_effect=lambda: self.clock), \
             mock.patch.object(production.time, 'sleep', side_effect=self.sleep):
            with self.assertRaises(production.ManagerDeadlineExpired):
                self.manager.call('PUT', '/v1/tenants/test', {}, deadline=5)
        self.assertEqual(request.call_count, 2)
        self.assertEqual([call.kwargs['timeout'] for call in request.call_args_list], [5, 2])

    def test_authorization_conflict_and_unconfirmed_423_fail_without_retry(self):
        cases=[(403,None),(409,None),(423,{'success':False,'error':{'code':'other','retryable':True}}),
               (423,{'success':False,'error':{'code':'mutation_locked','retryable':False}}),(423,[]),(423,b'not-json')]
        for status,payload in cases:
            with self.subTest(status=status,payload=payload), \
                 mock.patch.object(production.subprocess,'check_output',return_value='fixture-token'), \
                 mock.patch.object(production.urllib.request,'urlopen',side_effect=self.error(status,payload)) as request, \
                 mock.patch.object(production.time,'sleep') as sleep:
                with self.assertRaises(production.ManagerError) as failure:
                    self.manager.call('PUT','/v1/tenants/test',{})
                self.assertEqual(failure.exception.status,status)
                request.assert_called_once()
                sleep.assert_not_called()

    def test_transport_loss_is_classified_without_replaying_the_request(self):
        for error in (TimeoutError('timed out'), ConnectionResetError('reset'),
                      production.http.client.IncompleteRead(b'partial'),
                      production.urllib.error.URLError(TimeoutError('timed out')),
                      production.urllib.error.URLError(ConnectionResetError('reset'))):
            with self.subTest(error=type(error).__name__), \
                 mock.patch.object(production.subprocess, 'check_output', return_value='fixture-token'), \
                 mock.patch.object(production.urllib.request, 'urlopen', side_effect=error) as request, \
                 mock.patch.object(production.time, 'sleep') as sleep:
                with self.assertRaises(production.ManagerTransportUncertain):
                    self.manager.call('PUT', '/v1/tenants/test', {'initial_track': 'general-release'})
                request.assert_called_once()
                sleep.assert_not_called()

    def test_other_url_errors_are_not_treated_as_uncertain_transport(self):
        error = production.urllib.error.URLError('unknown host or TLS verification failure')
        with mock.patch.object(production.subprocess, 'check_output', return_value='fixture-token'), \
             mock.patch.object(production.urllib.request, 'urlopen', side_effect=error) as request, \
             mock.patch.object(production.time, 'sleep') as sleep:
            with self.assertRaises(production.urllib.error.URLError) as failure:
                self.manager.call('PUT', '/v1/tenants/test', {})
            self.assertIs(failure.exception, error)
            request.assert_called_once()
            sleep.assert_not_called()



class RuntimeReadinessRetryTests(unittest.TestCase):
    setUp = ManagerLockRetryTests.setUp
    sleep = ManagerLockRetryTests.sleep
    error = ManagerLockRetryTests.error
    success = ManagerLockRetryTests.success
    def ready_view(self):
        return {'track':'developer-preview','observed_at':self.clock,'observed':{
            'target':'kubernetes-linux-x86_64','installed_track':'developer-preview',
            'manifest_digest':'a'*64,'status':'ready','artifacts':{'studio':'version'},'feature_flags':{}}}

    def pending_error(self, **changes):
        detail={'code':'conflict','message':'selected workload image or readiness does not match','retryable':False}
        detail.update(changes)
        return self.error(409, {'success':False,'data':None,'error':detail})

    def await_ready(self, replies, deadline=15):
        response=self.success()
        response.status=200
        response.read.return_value=json.dumps({'success':True,'data':self.ready_view()}).encode()
        entry={'targets':{'kubernetes-linux-x86_64':{'components':['studio']}},
               'components':{'studio':{'version':'version'}},'feature_flags':{}}
        with mock.patch.object(production.subprocess,'check_output',return_value='never-log-token'), \
             mock.patch.object(production.urllib.request,'urlopen',side_effect=replies(response)) as request, \
             mock.patch.object(production.time,'time',side_effect=lambda:self.clock), \
             mock.patch.object(production.time,'sleep',side_effect=self.sleep):
            result=production.wait_ready(self.manager,'test','developer-preview','a'*64,entry,deadline)
        return result,request

    def test_confirmed_pending_readiness_retries_read_with_same_absolute_deadline(self):
        result,request=self.await_ready(lambda response:[self.pending_error(),response])
        self.assertEqual(result['manifest_digest'],'a'*64)
        self.assertEqual(self.delays,[10])
        self.assertEqual([call.kwargs['timeout'] for call in request.call_args_list],[15,5])
        self.assertTrue(all(call.args[0].method=='GET' for call in request.call_args_list))

    def test_pending_readiness_stops_at_deadline_without_extra_request(self):
        def replies(response):
            def pending(*args,**kwargs):raise self.pending_error()
            return pending
        with self.assertRaisesRegex(RuntimeError,'before its deadline'):
            self.await_ready(replies)
        self.assertEqual(self.clock,15)
        self.assertEqual(self.delays,[10,5])

    def test_other_errors_and_unverified_bodies_fail_once_without_leaking_message(self):
        cases=[self.pending_error(code='inconsistent_runtime'),self.pending_error(message='private-token'),
               self.pending_error(retryable=True),self.error(409,b'invalid'),self.error(409,b'x'*65537),
               self.error(403),self.error(500),self.error(409,{'success':True,'error':{'code':'conflict'}}),
               self.error(409,{'success':False,'error':{'code':'conflict','message':'selected workload image or readiness does not match','retryable':False}})]
        for error in cases:
            with self.subTest(error=error), self.assertRaises(production.ManagerError) as failure:
                self.await_ready(lambda response:[error,response])
            self.assertEqual(self.delays,[])
            self.assertNotIn('private-token',str(failure.exception))
            self.assertNotIn('never-log-token',str(failure.exception))

    def test_same_conflict_on_mutation_remains_an_error_without_pending_marker(self):
        with mock.patch.object(production.subprocess,'check_output',return_value='token'), \
             mock.patch.object(production.urllib.request,'urlopen',side_effect=self.pending_error()):
            with self.assertRaises(production.ManagerError) as failure:
                self.manager.call('PUT','/v1/tenants/test/runtime',{})
        self.assertEqual(failure.exception.code,'conflict')
        self.assertIsNone(failure.exception.condition)

class PreparationQualificationTests(unittest.TestCase):
    def test_controller_is_pinned_and_limited_to_stage_namespaces(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = root / 'tenant_service.py'
            script.write_text('# pinned controller')
            private = root / 'private.json'
            private.write_text(json.dumps(dict(namespaces=['team-fixture'])))
            context = dict(placement=dict(team_namespace='team-fixture'))
            config = dict(dependency_preparation=dict(fixtures={}, controller=dict(
                script=str(script), sha256=hashlib.sha256(script.read_bytes()).hexdigest(), config=str(private))))
            command = production.preparation_controller(config, [(context, None)], root)
            self.assertEqual(command[1], str(script))
            private.write_text(json.dumps(dict(namespaces=['team-unrelated'])))
            with self.assertRaisesRegex(ValueError, 'allowlist'):
                production.preparation_controller(config, [(context, None)], root)
            private.write_text(json.dumps(dict(namespaces=['team-fixture'], discover_tenants=True)))
            with self.assertRaisesRegex(ValueError, 'unrelated'):
                production.preparation_controller(config, [(context, None)], root)
            script.write_text('# replaced')
            with self.assertRaisesRegex(ValueError, 'pin differs'):
                production.preparation_controller(config, [(context, None)], root)
        with self.assertRaisesRegex(ValueError, 'requires dependency qualification'):
            production.preparation_controller({'dependency_images': {'dependency-preparation': 'image'}}, [], Path('/tmp'))

    def test_cold_gate_requires_every_browser_and_exact_owner(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            context = dict(identity=dict(tenant_id='tenant'), release_id='release', digest='manifest')
            processes, contexts = [(None, root)], [(context, None)]
            self.assertFalse(production.cold_preparation_ready(processes, contexts))
            marker = dict(schema_version=1, tenant_id='tenant', release_id='release', manifest_digest='manifest',
                          fixtures=[dict(cold=dict(validation_operation_id='run1')), dict(cold=dict(validation_operation_id='run2'))])
            path = root / 'dependency-preparation-cold.json'
            path.write_text(json.dumps(marker))
            self.assertTrue(production.cold_preparation_ready(processes, contexts))
            marker['tenant_id'] = 'other'
            path.write_text(json.dumps(marker))
            with self.assertRaisesRegex(ValueError, 'owner changed'):
                production.cold_preparation_ready(processes, contexts)


if __name__ == '__main__':
    unittest.main()
