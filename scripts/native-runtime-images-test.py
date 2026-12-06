"""Checks the retained-artifact boundary without a registry or live credentials."""
import hashlib,importlib.util,io,json,pathlib,tarfile,tempfile,unittest
from unittest.mock import patch
spec=importlib.util.spec_from_file_location('runtime_images',pathlib.Path(__file__).with_name('native-runtime-images.py'));runtime=importlib.util.module_from_spec(spec);spec.loader.exec_module(runtime)

class RuntimeBundle(unittest.TestCase):
 def setUp(self):
  self.temp=tempfile.TemporaryDirectory();self.root=pathlib.Path(self.temp.name);self.addCleanup(self.temp.cleanup)
  self.archives={};self.expected={'project_id':'oss-openshell-gateway-image-linux-amd64','build_id':'b'*64,'wrapper_source':'a'*40,'binary_source':'c'*40,'native_build':'d'*64,'native_receipt_sha256':'f'*64,'images':{}}
  for name in runtime.NAMES:
   config=json.dumps({'os':'linux','architecture':'amd64','config':{'Labels':{'org.opencontainers.image.version':'0.1.11-system.17','dev.tryhamster.openshell.wrapper-source':'a'*40,'dev.tryhamster.openshell.binary-source':'c'*40,'dev.tryhamster.openshell.native-build':'d'*64,'dev.tryhamster.openshell.native-receipt-sha256':'f'*64}}}).encode();cd='sha256:'+hashlib.sha256(config).hexdigest()
   manifest=json.dumps({'config':{'digest':cd},'layers':[]}).encode();md='sha256:'+hashlib.sha256(manifest).hexdigest();out=io.BytesIO()
   with tarfile.open(fileobj=out,mode='w') as tar:
    for path,raw in [('index.json',json.dumps({'manifests':[{'digest':md}]}).encode()),('blobs/sha256/'+md[7:],manifest),('blobs/sha256/'+cd[7:],config)]:
     info=tarfile.TarInfo(path);info.size=len(raw);tar.addfile(info,io.BytesIO(raw))
   self.archives[name+'.oci.tar']=out.getvalue();self.expected['images'][name]={'sha256':hashlib.sha256(out.getvalue()).hexdigest(),'size':len(out.getvalue()),'index_reference':'registry.example/'+name+'@sha256:'+'e'*64}
  self.lock=self.root/'lock.json';self.lock.write_text(json.dumps({'schema_version':1,'version':'0.1.11-system.17','platforms':{'linux/amd64':self.expected}}));self.addCleanup(patch.stopall);patch.object(runtime,'LOCK',self.lock).start()
  owner=self
  class Reader:
   failed=False
   def for_project(self,tenant,project):
    assert (tenant,project)==('oss',owner.expected['project_id']);return self
   def json(self,path):return {'build':{'state':'succeeded','source':{'commit_sha':'a'*40},'configuration':{'required_checks':['test']}},'result':{'outcome':{'status':'succeeded','checks':[{'name':'test','passed':not self.failed}],'artifacts':[{'name':name,'sha256':hashlib.sha256(data).hexdigest(),'size':len(data)} for name,data in owner.archives.items()]}}}
   def download(self,build,row,path):path.write_bytes(owner.archives[row['name']])
  self.api=Reader()
 def test_packages_both_exact_runtime_archives_and_measured_image_identities(self):
  directory=runtime.stage(self.api,'linux/amd64',self.root/'staged');value=runtime.validate(directory,'linux/amd64');self.assertEqual(set(value['images']),set(runtime.NAMES))
  payload=self.root/'payload';payload.mkdir();(payload/'keep').write_text('existing');proof=runtime.attach(payload,directory,'linux/amd64');self.assertEqual(proof['role'],'runtime-images');self.assertEqual((payload/'keep').read_text(),'existing');runtime.validate(payload/'runtime-images','linux/amd64')
 def test_failed_required_runtime_check_cannot_be_bundled(self):
  self.api.failed=True
  with self.assertRaisesRegex(ValueError,'checks are incomplete'):runtime.stage(self.api,'linux/amd64',self.root/'staged')
 def test_corrupt_retained_archive_cannot_be_bundled(self):
  directory=runtime.stage(self.api,'linux/amd64',self.root/'staged');(directory/'openshell-sandbox.oci.tar').write_bytes(b'altered')
  with self.assertRaisesRegex(ValueError,'archive differs'):runtime.validate(directory,'linux/amd64')
 def test_changed_registry_pin_cannot_substitute_a_runtime(self):
  directory=runtime.stage(self.api,'linux/amd64',self.root/'staged');p=directory/'images.json';value=json.loads(p.read_text());value['images']['openshell-supervisor']['reference']='other@sha256:'+'f'*64;p.write_text(json.dumps(value))
  with self.assertRaisesRegex(ValueError,'pin differs'):runtime.validate(directory,'linux/amd64')
 def test_mislabeled_architecture_cannot_be_bundled(self):
  directory=runtime.stage(self.api,'linux/amd64',self.root/'staged');expected=runtime.locked('linux/amd64')
  with self.assertRaisesRegex(ValueError,'architecture differs'):runtime.image_metadata(directory/'openshell-sandbox.oci.tar','linux/arm64',expected)
if __name__=='__main__':unittest.main()
