import base64
import copy
import hashlib
import io
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest
from types import SimpleNamespace
from unittest import mock
import uuid

import release_tenant_setup as setup

REAL_WRITE_BROKER_ENTRY = setup.write_broker_entry


class SetupTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name)
        self.release = 'a' * 64
        self.tenant = 'rt-' + self.release[:12] + '-p'
        operation = str(uuid.UUID(bytes=hashlib.sha256(f'{self.release}:123:{self.tenant}:provision'.encode()).digest()[:16]))
        self.context = dict(release_id=self.release, workflow_run_id='123', stage='developer-preview', digest='b' * 64,
            identity=dict(tenant_id=self.tenant, operation_id=operation, target=setup.kube.TARGET,
                          installation_id=str(uuid.uuid4()), instance_id='same'))
        self.expires = int(time.time()) + 600
        self.enrollment = dict(tenant_id=self.tenant, operation_id=operation, enrollment=dict(
            schema_version=1,purpose='release_qualification',release_id=self.release,workflow_run_id='123',
            stage=self.context['stage'],candidate_digest=self.context['digest'],expires_at=self.expires))
        self.ca = '-----BEGIN CERTIFICATE-----\npublic\n-----END CERTIFICATE-----'
        self.config = dict(release_id=self.release, workflow_run_id='123',
            knowledge={self.tenant: dict(endpoint='https://store.example.com', region='us-east-1', bucket='release-p',
                                         access_key='private-access', secret_key='private-secret')},
            vertex=dict(binding=dict(project_id='systems-project', location='global', model_id='gemini-4-hydrogen',
                                     service_account='platform-models@systems-project.iam.gserviceaccount.com'),
                policy=dict(max_calls=10, max_input_bytes=1024, max_output_bytes=1024, max_output_tokens=100,
                    duration_seconds=300, aggregate=dict(max_calls=20, max_input_bytes=2048,
                                                        max_output_bytes=2048, window_seconds=300))),
            broker=dict(url='https://model-broker.release-' + self.release[:12] + '-services.svc.cluster.local', ca_pem=self.ca))
        self.namespace = 'team-' + self.tenant
        self.objects = {}
        for kind, name, container in [('deployment', 'studio', 'studio'), ('statefulset', 'native-agent', 'native-agent'),
                                      ('statefulset', 'delivery-thread-owner', 'delivery-thread-owner')]:
            env = ([dict(name='STUDIO_MODEL_BROKER_AUTHORITY', valueFrom={'secretKeyRef': {'name':'model-broker-authority','key':'authority'}})]
                   if name == 'studio' else [dict(name='SYSTEM_AGENT_MODEL_PROVIDER', value='vertex'),
                                              dict(name='SYSTEM_AGENT_MODEL_ID', value='gemini-4-hydrogen')])
            self.objects[kind, name] = dict(metadata=dict(name=name, namespace=self.namespace, uid=str(uuid.uuid4()), resourceVersion='1', generation=1),
                spec=dict(replicas=1, template=dict(metadata=dict(labels={'app':name}), spec=dict(containers=[dict(name=container, image='image@sha256:'+'c'*64, env=env)]))),
                status=dict(observedGeneration=1, updatedReplicas=1, readyReplicas=1, availableReplicas=1,
                            currentRevision='same', updateRevision='same'))
        self.organization = '6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b'
        self.objects['secret', 'studio-env'] = dict(metadata=dict(name='studio-env', namespace=self.namespace, uid=str(uuid.uuid4()), resourceVersion='1'),
            data={'EXISTING': base64.b64encode(b'preserved').decode(),
                  'STUDIO_BOOTSTRAP_ORGANIZATION_ID': base64.b64encode(self.organization.upper().encode()).decode()})
        self.objects['secret', 'model-broker-authority'] = dict(data={'authority':base64.b64encode(b'existing').decode()})
        self.objects['configmap','platform-ca'] = dict(data={'ca.crt':self.ca})
        self.calls = []
        self.verifies = 0
        test = self
        class Cluster:
            def __init__(self, context, directory):
                self.namespace, self.prefix, self.env = test.namespace, ['kubectl'], {}
            def object(self, kind, name):
                return copy.deepcopy(test.objects[kind,name])
            def get(self, kind, name=None):
                return copy.deepcopy(test.objects[kind, name]) if name else {'items': []}
            def verify_release(self):
                test.verifies += 1
                return {'digest':test.context['digest']}, []
        broker = mock.patch.object(setup, 'write_broker_entry', return_value={'revision':1})
        broker.start()
        self.addCleanup(broker.stop)
        self.cluster = mock.patch.object(setup.kube, 'Cluster', Cluster)
        self.cluster.start()
        self.addCleanup(self.cluster.stop)
        self.runner = mock.patch.object(setup.transport, 'run', side_effect=self.command)
        self.runner.start()
        self.addCleanup(self.runner.stop)

    def command(self, command, env=None):
        self.calls.append(command)
        if 'create' in command:
            value = json.loads(Path(command[command.index('-f')+1]).read_text())
            value['metadata'].update(uid=str(uuid.uuid4()), resourceVersion='1')
            self.objects['networkpolicy', value['metadata']['name']] = value
            return json.dumps(value).encode()
        verb = 'patch' if 'patch' in command else 'get'
        offset = command.index(verb)
        key = tuple(command[offset+1:offset+3])
        if verb == 'patch':
            filename = next(item.split('=',1)[1] for item in command if item.startswith('--patch-file='))
            patch = json.loads(Path(filename).read_text())
            obj = self.objects[key]
            self.assertEqual(patch[0]['value'],obj['metadata']['uid'])
            self.assertEqual(patch[1]['value'],obj['metadata']['resourceVersion'])
            obj[patch[2]['path'][1:]] = patch[2]['value']
        return json.dumps(self.objects[key]).encode() if key in self.objects else b''

    def prepare(self):
        return setup.prepare(self.context,self.config,self.enrollment,['protected'],self.expires,self.directory)

    def test_complete_setup_preserves_images_and_unrelated_secret_then_retries_without_patch(self):
        original = copy.deepcopy(self.objects)
        receipt = self.prepare()
        self.assertEqual(receipt['manifest_digest'],self.context['digest'])
        self.assertEqual(self.verifies,2)
        data = self.objects['secret','studio-env']['data']
        self.assertEqual(data['EXISTING'],original['secret','studio-env']['data']['EXISTING'])
        for key in (('deployment','studio'),('statefulset','native-agent'),('statefulset','delivery-thread-owner')):
            before=original[key]['spec']['template']['spec']['containers'][0]
            after=self.objects[key]['spec']['template']['spec']['containers'][0]
            self.assertEqual(before['image'],after['image'])
        env={e['name']:e for e in self.objects['deployment','studio']['spec']['template']['spec']['containers'][0]['env']}
        self.assertNotIn('STUDIO_MODEL_BROKER_AUTHORITY',env)
        self.assertEqual(env['STUDIO_VERTEX_BROKER_AUTHORITY']['valueFrom']['secretKeyRef']['name'],'model-broker-authority')
        self.assertEqual(json.loads(env['STUDIO_VERTEX_BINDING_JSON']['value']),
            dict(tenant_id=self.tenant, binding=self.config['vertex']['binding'], platform_connection='derived'))
        self.calls=[]
        self.prepare()
        self.assertFalse(any('patch' in c for c in self.calls))
        self.assertNotIn('private-secret',repr(self.calls))
        self.assertFalse(list(self.directory.rglob('setup-*.json')))

    def test_broker_network_is_reciprocal_exact_scope_and_preserves_owner_token(self):
        owner=self.objects['statefulset','delivery-thread-owner']
        owner['spec']['template']['spec']['containers'][0]['env'].append(
            dict(name='SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE',value='/run/system-identity/model-broker-token'))
        self.prepare()
        peer={'namespaceSelector':{'matchLabels':{'kubernetes.io/metadata.name':'release-'+self.release[:12]+'-services'}},
              'podSelector':{'matchLabels':{'app.kubernetes.io/name':'cohort-model-broker'}}}
        egress=self.objects['networkpolicy','release-model-broker-egress']['spec']
        ingress=self.objects['networkpolicy','release-model-broker-ingress']['spec']
        self.assertEqual(egress['egress'],[{'to':[peer],'ports':[{'port':8443,'protocol':'TCP'}]}])
        self.assertEqual(ingress['ingress'],[{'from':[peer],'ports':[{'port':8443,'protocol':'TCP'}]}])
        env={x['name']:x.get('value') for x in owner['spec']['template']['spec']['containers'][0]['env']}
        self.assertEqual(env['SYSTEM_AGENT_MODEL_BROKER_URL'],self.config['broker']['url'])
        self.assertEqual(env['SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE'],'/run/system-identity/model-broker-token')
        self.objects['networkpolicy','release-model-broker-egress']['metadata']['ownerReferences'][0]['uid']='foreign'
        self.calls=[]
        with self.assertRaisesRegex(ValueError,'different owner'):self.prepare()
        self.assertFalse(any('patch' in c or 'create' in c for c in self.calls))

    def test_rejects_foreign_general_protected_expired_or_unknown_before_effects(self):
        for mutate in (lambda:setattr(self,'expires',0),
                       lambda:self.context.update(stage='general-release'),
                       lambda:self.context['identity'].update(tenant_id='customer'),
                       lambda:self.config.update(extra='no'),
                       lambda:self.enrollment.update(operation_id=str(uuid.uuid4())),
                       lambda:self.enrollment['enrollment'].update(candidate_digest='c'*64),
                       lambda:self.enrollment['enrollment'].update(stage='early-release'),
                       lambda:self.enrollment['enrollment'].update(expires_at=0)):
            with self.subTest(mutate=mutate):
                old = copy.deepcopy((self.config,self.context,self.enrollment,self.expires))
                mutate()
                with self.assertRaises(ValueError):self.prepare()
                self.assertEqual(self.calls,[])
                self.config,self.context,self.enrollment,self.expires=old
        with self.assertRaises(ValueError):setup.prepare(self.context,self.config,self.enrollment,[self.tenant],self.expires,self.directory)

    def test_vertex_policy_takes_an_optional_coding_block_within_studio_ranges(self):
        coding=dict(max_calls=300,max_output_tokens=16384,duration_seconds=3600,
                    max_input_bytes=1048576,max_output_bytes=524288,aggregate=dict(max_calls=3000))
        for valid in (coding, dict(max_calls=1000), dict(aggregate=dict(max_calls=1)), {}):
            with self.subTest(valid=valid):
                self.config['vertex']['policy']['coding']=valid
                self.prepare()
                env={e['name']:e for e in self.objects['deployment','studio']['spec']['template']['spec']['containers'][0]['env']}
                self.assertEqual(json.loads(env['STUDIO_VERTEX_POLICY_JSON']['value'])['coding'],valid)
        for invalid in (dict(max_calls=0), dict(max_calls=1001), dict(max_output_tokens=64001),
                        dict(duration_seconds=59), dict(max_input_bytes=1023), dict(max_output_bytes=16777217),
                        dict(aggregate=dict(max_calls=10001)), dict(aggregate=dict(window_seconds=3600)),
                        dict(max_calls=True), dict(unknown=1), [], dict(aggregate=[])):
            with self.subTest(invalid=invalid):
                self.calls=[]
                self.config['vertex']['policy']['coding']=invalid
                with self.assertRaises(ValueError):self.prepare()
                self.assertFalse(any('patch' in c for c in self.calls))

    def test_hosted_coding_is_an_optional_vertex_switch_on_by_default(self):
        def switch():
            env={e['name']:e for e in self.objects['deployment','studio']['spec']['template']['spec']['containers'][0]['env']}
            return env['STUDIO_HOSTED_CODING']['value']
        self.prepare()
        self.assertEqual(switch(),'1')
        self.config['vertex']['hosted_coding']=False
        self.prepare()
        self.assertEqual(switch(),'0')
        self.config['vertex']['hosted_coding']=True
        self.prepare()
        self.assertEqual(switch(),'1')
        self.config['vertex']['hosted_coding']=False
        self.prepare()
        self.assertEqual(switch(),'0')
        for invalid in (1, 'true', None):
            with self.subTest(invalid=invalid):
                self.calls=[]
                self.config['vertex']['hosted_coding']=invalid
                with self.assertRaises(ValueError):self.prepare()
                self.assertFalse(any('patch' in c for c in self.calls))

    def test_wrong_existing_model_or_missing_ca_never_mutates_secrets(self):
        self.objects['configmap','platform-ca']['data']['ca.crt']='different'
        with self.assertRaisesRegex(ValueError,'trust'):self.prepare()
        self.assertFalse(any('patch' in c for c in self.calls))
        self.objects['configmap','platform-ca']['data']['ca.crt']=self.ca
        self.objects['statefulset','native-agent']['spec']['template']['spec']['containers'][0]['env'][0]['value']='other'
        with self.assertRaisesRegex(ValueError,'model selection'):self.prepare()
        self.assertFalse(any('patch' in c for c in self.calls))

    def test_model_connection_id_matches_the_published_vectors(self):
        # The same vectors as Studio's `derived_connection_id_matches_the_published_vectors`.
        for tenant, organization, expected in (
                ('pcbdc1bcb6d8d4f2803', '6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b', '1d44a810-eca8-5ae4-93f5-419815c3d5bd'),
                ('tenant-fixture', '00000000-0000-4000-8000-000000000001', 'f7c55f9f-b954-5a78-b546-d8bd324b5fc1'),
                ('p52d0a1b2c3d4e5f6a7', 'd3b07384-d9a0-4c9b-8f6e-1a2b3c4d5e6f', '5f7c2146-5599-5e9d-a706-bf9d5d5a70b8'),
                ('A-Mixed-Case-Tenant', 'FFFFFFFF-FFFF-4FFF-BFFF-FFFFFFFFFFFF', 'c5d53560-956a-5c09-855e-103fcf343007'),
                ('release-0123456789ab', '12345678-1234-4123-8123-123456789abc', 'a2628150-b3f6-5cf7-8675-9995c765ff28')):
            with self.subTest(tenant=tenant):
                self.assertEqual(setup.model_connection_id(tenant, organization), expected)

    def test_missing_configured_organization_never_mutates(self):
        for value in (None, base64.b64encode(b'not-a-uuid').decode()):
            with self.subTest(value=value):
                data = self.objects['secret','studio-env']['data']
                data.pop('STUDIO_BOOTSTRAP_ORGANIZATION_ID', None)
                if value is not None:
                    data['STUDIO_BOOTSTRAP_ORGANIZATION_ID'] = value
                with self.assertRaisesRegex(ValueError,'configured organization'):self.prepare()
                self.assertFalse(any('patch' in c for c in self.calls))

    def test_early_uses_same_setup_and_optional_configuration_is_noop(self):
        self.assertIsNone(setup.prepare({},None,{},[],0,self.directory))
        self.context['identity']['tenant_id']='rt-'+self.release[:12]+'-e1'
        self.context['stage']='early-release'
        self.config['knowledge']={self.context['identity']['tenant_id']:self.config['knowledge'][self.tenant]}
        operation=str(uuid.UUID(bytes=hashlib.sha256(f"{self.release}:123:{self.context['identity']['tenant_id']}:provision".encode()).digest()[:16]))
        self.context['identity']['operation_id']=operation
        setup.validate(self.config,self.context,[],self.expires)

    def broker_cohort(self, stdout=None, readyz=None, **answer):
        """An owned cohort broker whose /readyz, read through a fake port-forward, reports `answer`
        over the default: the Secret's current config.json loaded in full. `stdout` replaces the
        port-forward's output and `readyz` the /readyz request."""
        cluster = setup.kube.Cluster(self.context, self.directory)
        namespace = 'release-' + self.release[:12] + '-services'
        namespace_uid = str(uuid.uuid4())
        self.context.update(project_id='oss-tenant-team-systems', placement={'verified':True}, release_cohort={
            'release_id':self.release,'workflow_run_id':'123','expires_at':self.expires,
            'resources':[dict(cluster='systems',kind='Namespace',name=namespace,namespace=None,uid=namespace_uid),
                         dict(cluster='sandboxes',kind='Namespace',name='release-'+self.release[:12]+'-gateway',namespace=None,uid=str(uuid.uuid4()))]})
        labels={'app.kubernetes.io/managed-by':'oss-release-cohort', 'platform.tryhamster.dev/release-cohort':self.release[:12]}
        annotations={'platform.tryhamster.dev/release-id':self.release,'platform.tryhamster.dev/workflow-run':'123',
                     'platform.tryhamster.dev/expires-at':str(self.expires)}
        self.objects['namespace',namespace]={'metadata':dict(name=namespace,uid=namespace_uid,labels=labels,annotations=annotations)}
        prior = dict(google_email=self.config['vertex']['binding']['service_account'], google_subject='existing-subject',
                     tenants=[{'tenant_id':'rt-'+self.release[:12]+'-e1','connections':[{'id':'preserve'}]}])
        encode=lambda b:base64.b64encode(b).decode()
        self.objects['secret','model-broker-runtime']=dict(metadata=dict(name='model-broker-runtime',namespace=namespace,
            uid=str(uuid.uuid4()),resourceVersion='1',labels=labels,annotations=annotations),
            data={'config.json':encode(json.dumps(prior).encode()),'other.authority':encode(b'preserved-authority')})
        dep=copy.deepcopy(self.objects['deployment','studio'])
        dep['metadata'].update(name='cohort-model-broker',namespace=namespace,labels=labels,annotations=annotations)
        dep['spec']['template']['spec']['initContainers']=[dict(name='broker-runtime-files',image='same-pinned-image',env=[dict(name='MODEL_BROKER_CONFIG_SHA256',value='old')])]
        self.objects['deployment','cohort-model-broker']=dep
        for name in ('model-broker-native','studio-tls'):
            self.objects['secret',name]={'data':{'fixture':encode(b'private-material')}}
        def build(adapter, tenants, catalog, existing):
            self.assertEqual(tenants,[self.tenant])
            self.assertEqual(catalog(self.tenant)['placement'],self.context['placement'])
            for name in ('model-broker-authority','model-broker-native','studio-tls'):
                adapter.existing('secret',self.namespace,name)
            value=json.loads(existing['config.json'])
            if not any(t['tenant_id']==self.tenant for t in value['tenants']):
                value['tenants'].append(dict(tenant_id=self.tenant,connections=[]))
            return {**existing,'config.json':json.dumps(value).encode(),self.tenant+'.authority':b'existing-authority'}
        materializer=SimpleNamespace(initial=lambda existing:json.loads(existing['config.json']),build=build)
        self.forwards=[]
        def forward(command, **kwargs):
            self.forwards.append(command)
            return SimpleNamespace(stdout=stdout or io.BytesIO(b'Forwarding from 127.0.0.1:43123 -> 8080\n'))
        def ready(url, timeout):
            self.assertEqual(url,'http://127.0.0.1:43123/readyz')
            loaded=base64.b64decode(self.objects['secret','model-broker-runtime']['data']['config.json'])
            return io.BytesIO(json.dumps({'configuration_sha256':hashlib.sha256(loaded).hexdigest(),'tenants_skipped':0,
                                          'rejected_sha256':None,**answer}).encode())
        for target,name,fake in ((setup,'load_materializer',mock.Mock(return_value=materializer)),
                                 (setup.subprocess,'Popen',forward),(setup.transport,'stop',mock.Mock()),
                                 (setup.urllib.request,'build_opener',lambda *handlers:SimpleNamespace(open=readyz or ready))):
            patcher=mock.patch.object(target,name,fake)
            patcher.start()
            self.addCleanup(patcher.stop)
        return cluster, namespace

    def write_entry(self, cluster):
        return REAL_WRITE_BROKER_ENTRY(self.context,self.config,cluster,self.directory,self.expires,Path('pinned-sre'),self.organization)

    def test_broker_registration_preserves_other_tenant_and_retries_without_restart(self):
        cluster, _ = self.broker_cohort()
        prior = json.loads(base64.b64decode(self.objects['secret','model-broker-runtime']['data']['config.json']))
        encode=lambda b:base64.b64encode(b).decode()
        result=self.write_entry(cluster)
        parsed=json.loads(base64.b64decode(self.objects['secret','model-broker-runtime']['data']['config.json']))
        self.assertEqual(parsed['tenants'][0],prior['tenants'][0])
        derived=setup.model_connection_id(self.tenant,self.organization)
        self.assertEqual(uuid.UUID(derived).version,5)
        self.assertEqual(parsed['tenants'][1]['connections'][0]['id'],derived)
        self.assertEqual((result['organization_id'],result['connection_id'],result['revision']),(self.organization,derived,1))
        self.calls=[]
        self.write_entry(cluster)
        self.assertFalse(any('patch' in c for c in self.calls))
        parsed['tenants'][1]['connections'][0]['id']='foreign'
        self.objects['secret','model-broker-runtime']['data']['config.json']=encode(json.dumps(parsed).encode())
        with self.assertRaisesRegex(ValueError,'Existing broker connection differs from the connection Studio derives'):
            self.write_entry(cluster)
        self.assertFalse(any('patch' in c for c in self.calls))

    def test_broker_readyz_reporting_the_written_configuration_in_full_passes(self):
        cluster, namespace = self.broker_cohort()
        result = self.write_entry(cluster)
        written = base64.b64decode(self.objects['secret','model-broker-runtime']['data']['config.json'])
        self.assertEqual(result['config_sha256'], hashlib.sha256(written).hexdigest())
        self.assertEqual(self.forwards, [['kubectl', '--namespace=' + namespace, 'port-forward', '--address=127.0.0.1',
                                          'deployment/cohort-model-broker', ':8080']])
        setup.transport.stop.assert_called_once()

    def test_broker_readyz_with_a_skipped_entry_fails(self):
        cluster, _ = self.broker_cohort(tenants_skipped=1)
        with self.assertRaisesRegex(ValueError, 'Model broker skipped 1 tenant entries of the configuration written; '
                                    'their tenant_skipped lines are in the broker log'):
            self.write_entry(cluster)
        setup.transport.stop.assert_called_once()

    def test_broker_readyz_with_a_stale_configuration_fails(self):
        cluster, _ = self.broker_cohort(configuration_sha256='0' * 64)
        with self.assertRaisesRegex(ValueError, r'Model broker loaded configuration 0{64} instead of the one written \([a-f0-9]{64}\)'):
            self.write_entry(cluster)

    def test_broker_port_forward_that_never_prints_fails_in_time(self):
        printed = threading.Event()
        self.addCleanup(printed.set)
        silent = SimpleNamespace(readline=lambda: (printed.wait(), b'')[1])
        cluster, _ = self.broker_cohort(stdout=silent)
        with mock.patch.object(setup, 'BROKER_READYZ_SECONDS', 0.2):
            with self.assertRaisesRegex(ValueError, 'Model broker did not answer /readyz within 0.2 seconds: '
                                        'its port-forward did not start'):
                self.write_entry(cluster)
        setup.transport.stop.assert_called_once()

    def test_broker_readyz_request_that_fails_fails_with_its_own_message(self):
        def refused(url, timeout):
            raise ConnectionRefusedError(61, 'Connection refused')
        cluster, _ = self.broker_cohort(readyz=refused)
        with self.assertRaisesRegex(ValueError, r'^Model broker did not answer /readyz$'):
            self.write_entry(cluster)
        setup.transport.stop.assert_called_once()

    def test_broker_image_older_than_the_script_fails_with_its_own_message(self):
        def empty(url, timeout):  # an older broker image (before 8e20ed5ce): 200 with an empty body
            return io.BytesIO(b'')
        def unenrolled(url, timeout):  # an older broker image (before 8e20ed5ce) before a connection is enrolled: 503
            raise setup.urllib.request.HTTPError(url, 503, 'Service Unavailable', {}, io.BytesIO(b''))
        for readyz in (empty, unenrolled):
            with self.subTest(readyz.__name__):
                cluster, _ = self.broker_cohort(readyz=readyz)
                with self.assertRaisesRegex(ValueError, 'Model broker image is older than this script expects: '
                                            'its /readyz has no configuration_sha256 or tenants_skipped'):
                    self.write_entry(cluster)


class StageOrderingTests(unittest.TestCase):
    def test_setup_and_normal_model_selection_finish_before_fixture_or_observation(self):
        import release_production_tests as production
        events=[]
        entry={'targets':dict.fromkeys(production.TARGETS)}
        record=dict(digest='a'*64,source_digest='b'*64,entry=entry,source_entry=entry,
                    production_test={'workflow_run_id':123})
        rollout=SimpleNamespace(PREFIX='gs://tests',LIVE='live',__file__='/pinned/rollout/rollout.py',
            verify=lambda *args:{'tracks':{'general-release':{}}},tracks=SimpleNamespace(digest=lambda value:'c'*64))
        storage=mock.Mock()
        storage.get.side_effect=lambda uri:(b'live',1) if uri=='live' else None
        config=dict(protected_tenant_ids=['stable'],identities={r:{'owner':{},'user':{}} for r in ('early-1','early-2')},
                    tenant_setup={'vertex':{'binding':{}}})
        manager=mock.Mock()
        def call(method,path,*args,**kwargs):
            tenant=path.split('/')[3]
            return dict(operation_id=production.operation_id(record['digest'],123,tenant),public_url='https://'+tenant+'.example.com')
        manager.call.side_effect=call
        def ready(*args):
            events.append('ready')
            return dict(installation_id='same',instance_id='same',target=setup.kube.TARGET)
        organization='6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b'
        def prepare(context,*args,**kwargs):
            events.append('setup')
            tenant=context['identity']['tenant_id']
            return {'broker':{'organization_id':organization,'connection_id':setup.model_connection_id(tenant,organization)}}
        def browser(directory,context,mode,state,*args):
            events.append(mode)
            if mode=='seed':state.write_text('{}')
        contexts=[]
        def fixture(directory,context,*args,**kwargs):
            events.append('fixture')
            contexts.append(context)
            raise RuntimeError('stop after preparation')
        with tempfile.TemporaryDirectory() as root, \
             mock.patch.object(production,'stable_selection',return_value={}), \
             mock.patch.object(production,'cohort_enrollment_descriptor'), \
             mock.patch.object(production,'enroll_stage',return_value=(record,int(time.time())+600)), \
             mock.patch.object(production,'provision',return_value={'project_id':'systems-project'}), \
             mock.patch.object(production,'wait_ready',side_effect=ready), \
             mock.patch.object(setup,'prepare',side_effect=prepare), \
             mock.patch.object(production,'browser',side_effect=browser), \
             mock.patch.object(production,'prepare_fixture',side_effect=fixture):
            with self.assertRaisesRegex(RuntimeError,'stop after preparation'):
                production.run_stage(record,'early-release',rollout,storage,None,Path(root),config,manager)
        self.assertEqual(events,['ready','setup','ready','seed','fixture'])
        tenant=contexts[0]['identity']['tenant_id']
        self.assertEqual(contexts[0]['model_connection'],
            {'organization_id':organization,'connection_id':setup.model_connection_id(tenant,organization)})


if __name__ == '__main__':
    unittest.main()
