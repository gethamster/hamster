import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC=importlib.util.spec_from_file_location('local_system_promotion',Path(__file__).parents[1]/'scripts/local_system_promotion.py')
promotion=importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(promotion)

class SystemPromotionTests(unittest.TestCase):
    def inputs(self):
        image='127.0.0.1:17350/foundry/system@sha256:'+'a'*64
        release={'schema_version':1,'state':'succeeded','tenant_id':'foundry','project_id':promotion.local_stack.project_map('foundry')['system'],'idempotency_key':'release-system-1','thread_id':'thread','brief_id':'brief','run_id':'run','branch_ref':'refs/heads/run','validation_id':'validated','preview_id':'preview','actor_id':'foundry-operator','commit_sha':'b'*40,'validated_tree_sha':'c'*40,'expected_main_head':'d'*40,'merge_commit_sha':'e'*40,'artifact_digest':'registry:5000/foundry/system@sha256:'+'a'*64}
        build={'schema_version':1,'component':'signals','built_commit':'b'*40,'tree_sha':'c'*40,'image':image,'artifact_digest':'sha256:'+'a'*64,'platform':'linux/arm64','recipe_hash':'f'*64}
        lock={'schema_version':1,'platform':'linux/arm64','images':{name:'127.0.0.1:17450/'+name+'@sha256:'+'9'*64 for name in promotion.local_stack.REQUIRED_IMAGES}}
        return release,build,lock

    def test_source_identity_and_reviewed_digest_cannot_be_substituted(self):
        release,build,_=self.inputs();promotion.validate_association('signals',release,build)
        for field,value in [('tree_sha','0'*40),('built_commit','0'*40),('artifact_digest','sha256:'+'0'*64)]:
            changed=dict(build);changed[field]=value
            with self.assertRaises(ValueError):promotion.validate_association('signals',release,changed)
        with self.assertRaisesRegex(ValueError,'different component'):promotion.validate_association('discover',release,build)
        release['state']='held'
        with self.assertRaises(ValueError):promotion.validate_association('signals',release,build)
        with self.assertRaises(ValueError):promotion.validate_association('registry',release,build)

    def test_candidate_changes_exactly_one_allowlisted_component(self):
        _,build,lock=self.inputs();updated=promotion.candidate_lock(lock,'signals',build['image'].replace('17350','17450'))
        self.assertEqual([name for name in lock['images'] if lock['images'][name]!=updated['images'][name]],['signals'])
        self.assertEqual(updated['platform'],lock['platform'])

    def test_component_deploy_uses_existing_digest_without_starting_other_services(self):
        with tempfile.TemporaryDirectory() as directory:
            _,local,_,build,lock=self.setup_state(directory)
            image=build['image'].replace('17350','17450')
            promotion.local_stack.write_private(local/'images.json',promotion.candidate_lock(lock,'signals',image))
            with patch.object(promotion.local_stack,'check_disk'), \
                 patch.object(promotion.local_stack,'check_docker_disk'), \
                 patch.object(promotion.local_stack,'run') as run:
                promotion.deploy_component(local,'signals')
            compose=json.loads((local/'compose.json').read_text())
            self.assertEqual(compose['services']['signals']['image'],image)
            command=run.call_args.args[0]
            self.assertEqual(command[-7:],['up','-d','--no-deps','--no-build','--pull','never','signals'])
            self.assertNotIn('walgit',command)
            self.assertEqual(run.call_count,1)

    def setup_state(self,directory):
        foundry=Path(directory)/'foundry';local=Path(directory)/'local'
        promotion.local_stack.initialize('foundry',foundry);promotion.local_stack.initialize('local',local)
        release,build,lock=self.inputs();promotion.local_stack.write_private(local/'images.json',lock)
        return foundry,local,release,build,lock

    def test_promotion_deploys_existing_artifact_and_preserves_original_provenance(self):
        with tempfile.TemporaryDirectory() as directory:
            foundry,local,release,build,lock=self.setup_state(directory)
            with patch.object(promotion,'fetch_release',return_value=release),patch.object(promotion,'copy_artifact',return_value=build['image'].replace('17350','17450')) as copy,patch.object(promotion.local_stack,'run') as run,patch.object(promotion,'deploy_component') as deploy,patch.object(promotion,'verify_running_component'),patch.object(promotion.local_stack,'status',return_value={'all_endpoints_healthy':True}) as status:
                result=promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1')
                self.assertEqual(result['state'],'succeeded');self.assertEqual(result['association']['built_commit'],build['built_commit']);self.assertEqual(result['association']['merge_commit_sha'],release['merge_commit_sha'])
                copy.assert_called_once();deploy.assert_called_once_with(local.resolve(),'signals')
                commands=[call.args[0] for call in run.call_args_list];self.assertTrue(all('build' not in command and 'cargo' not in command for command in commands));self.assertIn('pull',commands[0])
                again=promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1')
                self.assertEqual(again,result);self.assertEqual(deploy.call_count,1)

    def test_changed_manifest_holds_before_artifact_copy_or_deploy(self):
        with tempfile.TemporaryDirectory() as directory:
            foundry,local,release,build,lock=self.setup_state(directory)
            with patch.object(promotion,'fetch_release',return_value=release),patch.object(promotion,'copy_artifact') as copy,patch.object(promotion,'deploy_component') as deploy:
                with self.assertRaisesRegex(ValueError,'manifest changed'):promotion.promote(foundry,local,'signals','release-system-1',build,'0'*64,'promotion-1')
                copy.assert_not_called();deploy.assert_not_called()

    def test_lost_deployment_response_retries_same_manifest_without_rebuild(self):
        with tempfile.TemporaryDirectory() as directory:
            foundry,local,release,build,lock=self.setup_state(directory)
            with patch.object(promotion,'fetch_release',return_value=release),patch.object(promotion,'copy_artifact',return_value=build['image'].replace('17350','17450')),patch.object(promotion.local_stack,'run'),patch.object(promotion,'deploy_component',side_effect=[OSError('lost response'),None]) as deploy,patch.object(promotion,'verify_running_component'),patch.object(promotion.local_stack,'status',return_value={'all_endpoints_healthy':True}):
                failed=promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1');self.assertEqual(failed['state'],'retryable_failure')
                result=promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1');self.assertEqual(result['state'],'succeeded');self.assertEqual(deploy.call_count,2)


    def test_registry_copy_preserves_manifest_and_blob_bytes(self):
        import hashlib
        import io
        import urllib.parse
        import urllib.error
        _,build,_=self.inputs()
        config=json.dumps({'architecture':'arm64','os':'linux','config':{'Labels':{'org.opencontainers.image.revision':build['built_commit'],'sh.horde.tree':build['tree_sha'],'sh.horde.recipe':build['recipe_hash'],'sh.horde.component':build['component']}}}).encode()
        layer=b'precompiled application bytes'
        sha=lambda data:'sha256:'+hashlib.sha256(data).hexdigest()
        body=json.dumps({'schemaVersion':2,'config':{'digest':sha(config),'size':len(config)},'layers':[{'digest':sha(layer),'size':len(layer)}]}).encode()
        build['image']='127.0.0.1:17350/foundry/system@'+sha(body)
        build['artifact_digest']=sha(body)
        blobs={sha(config):config,sha(layer):layer};uploaded={};manifest_put=[]
        class Response(io.BytesIO):
            def __init__(self,data=b'',headers=None):super().__init__(data);self.headers=headers or {}
        def request(url,method='GET',data=None,headers=None):
            parsed=urllib.parse.urlparse(url)
            if method=='HEAD':raise urllib.error.HTTPError(url,404,'absent',{},None)
            if method=='POST':return Response(headers={'Location':'http://127.0.0.1:17450/v2/foundry/system/blobs/uploads/upload'})
            if method=='PUT' and '/uploads/' in parsed.path:
                received=data.read();digest=urllib.parse.parse_qs(parsed.query)['digest'][0];self.assertEqual(sha(received),digest);uploaded[digest]=received;return Response()
            if method=='PUT':manifest_put.append(data);return Response()
            if '/manifests/' in parsed.path:return Response(body,{'Content-Type':'application/vnd.oci.image.manifest.v1+json'})
            return Response(blobs[parsed.path.rsplit('/',1)[1]])
        with patch.object(promotion,'registry_request',side_effect=request):
            result=promotion.copy_artifact(build)
        self.assertEqual(result,'127.0.0.1:17450/foundry/system@'+sha(body))
        self.assertEqual(manifest_put,[body]);self.assertEqual(uploaded,blobs)

    def test_idempotency_key_cannot_change_component(self):
        with tempfile.TemporaryDirectory() as directory:
            foundry,local,release,build,lock=self.setup_state(directory)
            with patch.object(promotion,'fetch_release',return_value=release),patch.object(promotion,'copy_artifact',return_value=build['image'].replace('17350','17450')),patch.object(promotion.local_stack,'run'),patch.object(promotion,'deploy_component'),patch.object(promotion,'verify_running_component'),patch.object(promotion.local_stack,'status',return_value={'all_endpoints_healthy':True}):
                promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1')
                with self.assertRaisesRegex(ValueError,'different component'):
                    promotion.promote(foundry,local,'deliver','release-system-1',build,promotion.manifest_hash(lock),'promotion-1')

    def test_unhealthy_local_is_recoverable_and_never_reported_as_success(self):
        with tempfile.TemporaryDirectory() as directory:
            foundry,local,release,build,lock=self.setup_state(directory)
            with patch.object(promotion,'fetch_release',return_value=release),patch.object(promotion,'copy_artifact',return_value=build['image'].replace('17350','17450')),patch.object(promotion.local_stack,'run'),patch.object(promotion,'deploy_component'),patch.object(promotion,'verify_running_component'),patch.object(promotion.local_stack,'status',side_effect=[{'all_endpoints_healthy':False},{'all_endpoints_healthy':True}]):
                first=promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1')
                self.assertEqual(first['state'],'retryable_failure')
                second=promotion.promote(foundry,local,'signals','release-system-1',build,promotion.manifest_hash(lock),'promotion-1')
                self.assertEqual(second['state'],'succeeded')


    def test_success_requires_actual_running_component_identity(self):
        with patch.object(promotion.local_stack,'scoped_container',return_value='a'*12),patch.object(promotion.local_stack,'run',side_effect=[json.dumps({'configured':'image@sha256:accepted','image_id':'id-old','running':True}),json.dumps('id-new')]):
            with self.assertRaisesRegex(ValueError,'differs from promoted artifact'):
                promotion.verify_running_component('signals','image@sha256:accepted')


    def test_component_label_is_verified_from_immutable_registry_config(self):
        import hashlib
        import io
        _,build,_=self.inputs()
        config=json.dumps({'architecture':'arm64','os':'linux','config':{'Labels':{'org.opencontainers.image.revision':build['built_commit'],'sh.horde.tree':build['tree_sha'],'sh.horde.recipe':build['recipe_hash'],'sh.horde.component':'discover'}}}).encode()
        digest=lambda value:'sha256:'+hashlib.sha256(value).hexdigest()
        body=json.dumps({'config':{'digest':digest(config),'size':len(config)},'layers':[]}).encode()
        build['image']='127.0.0.1:17350/foundry/system@'+digest(body)
        class Response(io.BytesIO):
            def __init__(self,data):super().__init__(data);self.headers={'Content-Type':'application/vnd.oci.image.manifest.v1+json'}
        with patch.object(promotion,'registry_request',side_effect=[Response(body),Response(config)]) as request:
            with self.assertRaisesRegex(ValueError,'provenance does not match'):
                promotion.copy_artifact(build)
            self.assertEqual(request.call_count,2)

if __name__=='__main__':unittest.main()
