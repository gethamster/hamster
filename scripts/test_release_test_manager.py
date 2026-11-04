import copy
import json
import time
import unittest
from unittest.mock import Mock, patch

import release_test_manager as manager
import release_production_tests as production


def fixture():
    release = 'a' * 64
    target = dict(schema_version=1, project_id='oss-dashboard-512906', region='us-central1',
                  service='tenant-manager-candidate-test', uid='12345678-1234-1234-1234-123456789012',
                  url='https://tenant-manager-candidate-test-abc-uc.a.run.app', release_id=release,
                  workflow_run_id='123', tenant_ids=['rt-' + 'a' * 12 + '-' + r for r in ('p', 'e1', 'e2')],
                  image='us-central1-docker.pkg.dev/oss-foundry/dashboard/tenant-manager@sha256:' + 'b' * 64)
    config = dict(manager_url='https://production.example', manager_invoker_service_account='original@example',
                  protected_tenant_ids=['stable'], release_cohort=dict(release_id=release, workflow_run_id='123',
                  expires_at=int(time.time()) + 100), test_manager=target,
                  release_test_services=dict(release_id=release,workflow_run_id='123'))
    service = dict(metadata=dict(name=target['service'], uid=target['uid'], labels={
        'managed-by':'dashboard-manager-candidate', 'dashboard-candidate':target['service'],
        'system-release-prefix':release[:32], 'system-release-suffix':release[32:], 'system-release-workflow':'123'}),
        status=dict(url=target['url'], conditions=[dict(type='Ready', status='True')],
                    latestReadyRevisionName='candidate-00001', latestCreatedRevisionName='candidate-00001',
                    traffic=[dict(revisionName='candidate-00001',percent=100)]),
        spec=dict(template=dict(spec=dict(serviceAccountName='candidate-test@oss-dashboard-512906.iam.gserviceaccount.com',
                                         containers=[dict(image=target['image'],env=[
            dict(name='TENANT_STATE_BUCKET',value='owned-candidate-state'),
            dict(name='TENANT_PUBLICATION_SCOPE_JSON',value=json.dumps(dict(namespace='platform-tenant-ingress-'+release[:12],tenant_ids=target['tenant_ids']))),
            dict(name='TENANT_RELEASE_TEST_SERVICES_JSON',value=json.dumps(config['release_test_services']))])]))))
    policy = dict(bindings=[dict(role='roles/run.invoker', members=[
        'serviceAccount:system-release-automation@oss-foundry.iam.gserviceaccount.com'])])
    return config, service, policy


class TestManager(unittest.TestCase):
    def test_live_identity_and_private_invocation_are_required(self):
        config, service, policy = fixture()
        run = Mock(side_effect=[json.dumps(service), json.dumps(policy)])
        self.assertEqual(manager.verify(config['test_manager'], config, run), config['test_manager'])
        for call in run.call_args_list:
            self.assertIn('--project=oss-dashboard-512906', call.args[0])
            self.assertIn('--region=us-central1', call.args[0])
        for mutate in (lambda s:s['metadata'].update(uid='changed'),
                       lambda s:s['status'].update(url='https://other.run.app'),
                       lambda s:s['spec']['template']['spec']['containers'][0]['env'][1].update(value='{}'),
                       lambda s:s['status'].update(traffic=[dict(revisionName='old',percent=100)]),
                       lambda s:s['metadata']['labels'].update({'system-release-workflow':'456'}),
                       lambda s:s['spec']['template']['spec']['containers'][0].update(image='changed')):
            changed = copy.deepcopy(service); mutate(changed)
            with self.assertRaises(ValueError):
                manager.verify(config['test_manager'], config, Mock(return_value=json.dumps(changed)))
        policy['bindings'][0]['members'].append('allUsers')
        with self.assertRaises(ValueError):
            manager.verify(config['test_manager'], config, Mock(side_effect=[json.dumps(service), json.dumps(policy)]))

    def test_foreign_scope_and_url_fail_before_cloud_calls(self):
        for field, value in [('project_id','foreign'), ('url','https://arbitrary.example'),
                             ('tenant_ids',['stable']), ('release_id','c'*64)]:
            config, _, _ = fixture(); config['test_manager'][field] = value; run = Mock()
            with self.assertRaises(ValueError): manager.verify(config['test_manager'], config, run)
            run.assert_not_called()

    def route(self):
        config, _, _ = fixture()
        with patch.object(manager, 'verify', return_value=config['test_manager']):
            return manager.Route(config), config

    def test_protected_reads_keep_original_destination_and_identity(self):
        route, config = self.route()
        self.assertEqual(route.select('GET','/v1/tenants/stable/runtime',None),
                         (config['manager_url'], config['manager_invoker_service_account']))
        for method, path in [('PUT','/v1/tenants/stable'),('DELETE','/v1/tenants/stable/release-test'),
                             ('GET','/v1/tenants/foreign'),('PUT','/v1/tenants/foreign')]:
            with self.assertRaises(ValueError): route.select(method,path,None)

    def test_test_requests_use_only_verified_origin_and_owned_operations(self):
        route, config = self.route(); tenant = config['test_manager']['tenant_ids'][0]
        expected = (config['test_manager']['url'], None)
        for method in ('GET','PUT','DELETE'):
            self.assertEqual(route.select(method,'/v1/tenants/'+tenant+'/release-test',None),expected)
        with self.assertRaises(ValueError): route.select('GET','/v1/operations/operation',None)
        route.observe('/v1/tenants/'+tenant,dict(tenant_id=tenant, operation_id='operation'))
        self.assertEqual(route.select('GET','/v1/operations/operation',None), expected)
        with self.assertRaises(ValueError): route.observe('/v1/tenants/'+tenant,dict(tenant_id='foreign',operation_id='other'))
        report=dict(tenant_id=tenant, release_id=config['test_manager']['release_id'])
        self.assertEqual(route.select('POST','/v1/runtime/tracks/canary',report),expected)
        with self.assertRaises(ValueError): route.select('POST','/v1/runtime/tracks/canary',{**report,'tenant_id':'stable'})

    def test_empty_override_preserves_existing_transport(self):
        config, _, _ = fixture(); config.pop('test_manager'); route = manager.Route(config)
        self.assertEqual(route.select('GET','/existing',None),(config['manager_url'],config['manager_invoker_service_account']))

    def test_audience_is_selected_before_token_minting(self):
        config, _, _ = fixture(); tenant=config['test_manager']['tenant_ids'][0]
        response=Mock(); response.__enter__=Mock(return_value=response); response.__exit__=Mock(return_value=False)
        response.status=200; response.read.return_value=json.dumps({'success':True,'data':{}}).encode()
        with patch.object(manager,'verify',return_value=config['test_manager']), \
             patch.object(production.subprocess,'check_output',return_value='private-token') as token, \
             patch.object(production.urllib.request,'urlopen',return_value=response) as request, \
             patch.dict('os.environ',{'GITHUB_ACTIONS':'true'}):
            client=production.Manager(config)
            client.call('GET','/v1/tenants/'+tenant)
            self.assertIn('--audiences='+config['test_manager']['url'],token.call_args.args[0])
            self.assertFalse(any(x.startswith('--impersonate') for x in token.call_args.args[0]))
            self.assertEqual(request.call_args.args[0].full_url,config['test_manager']['url']+'/v1/tenants/'+tenant)
            client.call('GET','/v1/tenants/stable/runtime')
            self.assertIn('--audiences='+config['manager_url'],token.call_args.args[0])
            self.assertIn('--impersonate-service-account='+config['manager_invoker_service_account'],token.call_args.args[0])
            self.assertEqual(request.call_args.args[0].full_url,config['manager_url']+'/v1/tenants/stable/runtime')
            token.reset_mock()
            with self.assertRaises(ValueError):client.call('PUT','/v1/tenants/stable')
            token.assert_not_called()

    def test_public_override_preserves_private_inputs(self):
        config, _, _ = fixture(); target=config.pop('test_manager'); config['identities']={'private':'unchanged'}
        value=production.configuration_payload(json.dumps(config),test_manager=json.dumps(target))
        self.assertEqual(value['manager_url'],config['manager_url']); self.assertEqual(value['identities'],config['identities'])
        self.assertEqual(value['test_manager'],target)

    def test_private_setup_is_scoped_and_preserves_original_credentials(self):
        import time
        release = 'a' * 64
        tenants = ['rt-' + release[:12] + '-' + role for role in ('p', 'e1', 'e2')]
        private = dict(manager_url='https://original.test', identities={'private': 'preserved'},
                       protected_tenant_ids=['stable'])
        cohort = dict(release_id=release, workflow_run_id='123',
                      expires_at=int(time.time()) + 600)
        knowledge = dict(endpoint='https://store.test', bucket='private', access_key='private',
                         secret_key='private', region='auto')
        setup = dict(release_id=release, workflow_run_id='123', knowledge={t: knowledge for t in tenants})
        public = dict(preview_host_prefix='test', release_cohort=cohort,
                      release_test_services=dict(tenant_ids=tenants), dependency_images={})
        value = production.configuration_payload(json.dumps(private), json.dumps(public), tenant_setup=json.dumps(setup))
        self.assertEqual(value['identities'], private['identities'])
        self.assertEqual(value['tenant_setup'], setup)
        for changed in (dict(setup, release_id='b' * 64), dict(setup, workflow_run_id='124'),
                        dict(setup, knowledge={**setup['knowledge'], 'foreign': knowledge}),
                        dict(setup, knowledge={tenants[0]: knowledge})):
            with self.assertRaises(ValueError):
                production.configuration_payload(json.dumps(private), json.dumps(public), tenant_setup=json.dumps(changed))
        with self.assertRaises(ValueError):
            production.configuration_payload(json.dumps(private), tenant_setup=json.dumps(setup))


if __name__ == '__main__': unittest.main()
