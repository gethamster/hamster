#!/usr/bin/env python3
"""Add a verified native identity archive and bootstrap lifecycle to an existing catalog."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import tarfile

spec=importlib.util.spec_from_file_location("identity_run",Path(__file__).with_name("run.py"))
boot=importlib.util.module_from_spec(spec)
spec.loader.exec_module(boot)


def assemble(catalog, archive, studio_origin, identity_port):
    local_origin=boot.canonical_origin(studio_origin).scheme=="http"
    # Both native renderers supply this existing field after applying owner/host configuration.
    launch_origin="{config:studio.STUDIO_PUBLIC_ORIGIN}" if local_origin else studio_origin
    if not 1024<=identity_port<=65535: raise ValueError("invalid identity listener port")
    with tarfile.open(archive) as source:
        files={member.name:member for member in source.getmembers()}
        if any(not member.isfile() or member.name.startswith('/') or '..' in Path(member.name).parts for member in files.values()):
            raise ValueError("identity archive requires regular relative files")
        receipt=json.load(source.extractfile(files['identity-build.json']))
        binary=source.extractfile(files['bin/zitadel']).read()
        if receipt.get('upstreamCommit')!=boot.REVISION or receipt.get('loopbackOnly') is not True or hashlib.sha256(binary).hexdigest()!=receipt.get('binarySha256'):
            raise ValueError("identity archive does not contain the verified loopback-only binary")
        if 'bin/run.py' not in files: raise ValueError("identity archive lacks its native provisioning launcher")
        # run.py reads the build it serves from bin/identity-pin.json: without it, sign-in cannot start.
        if 'bin/identity-pin.json' not in files: raise ValueError("identity archive lacks the identity pin its launcher reads")
        pin=json.load(source.extractfile(files['bin/identity-pin.json']))
        if pin.get('revision')!=receipt.get('upstreamCommit'): raise ValueError("identity archive's pin names another build than its receipt")
    value=json.loads(json.dumps(catalog))
    services=value['profile']['services']
    if not {'postgres','studio'}.issubset(services): raise ValueError("native identity requires the existing PostgreSQL and Studio services")
    platform=dict(receipt['platform'])
    if platform['architecture']=='amd64': platform['architecture']='x86_64'
    studio_artifact=value['profile']['artifacts'][services['studio']['artifact']]
    if platform!=studio_artifact['platform']: raise ValueError("identity archive platform differs from Studio")
    identity={'archive':archive.name,'sha256':hashlib.sha256(archive.read_bytes()).hexdigest(),'bytes':archive.stat().st_size,'sourceCommit':boot.REVISION,'platform':platform}
    value['profile']['artifacts']['zitadel']=identity
    services['identity']={'artifact':'zitadel','role':'service','executable':'bin/run.py','interpreter':'python3','ports':{'http':identity_port},'stateDirectories':['config/studio-identity'],'inheritEnvironment':[], 'environment':{},
        'arguments':['--state-dir','{state}/config/studio-identity','--native-binary','{artifact}/bin/zitadel','--postgres-admin-service-file','{state}/config/identity-postgres.service','--psql','{artifact:postgresql}/bin/psql','--postgres-port','{port:postgres/http}','--studio-origin',launch_origin,'--issuer',studio_origin,'--port','{port:identity/http}','--identity-mode','local' if local_origin else 'hosted','--database','studio_identity','--role','studio_identity','--apply','--foreground']}
    # The public issuer routes discovery/OAuth through Studio's owning reverse proxy.
    # For a direct local identity listener the issuer is its loopback origin instead.
    if local_origin:
        issuer='http://localhost:{port:identity/http}'
        services['identity']['arguments'][services['identity']['arguments'].index('--issuer')+1]=issuer
    services['studio']['environment']['SYSTEM_IDENTITY_CONFIG_FILE']='{state}/config/studio-identity/backend.json'
    value['order']=[name for name in value['order'] if name!='identity']
    value['order'].insert(value['order'].index('studio'),'identity')
    if value['order'].index('postgres')>value['order'].index('identity'): raise ValueError("PostgreSQL must precede identity and Studio")
    value.setdefault('readiness',{})['identity']={'http':'http://127.0.0.1:{port:identity/http}/debug/ready'}
    files=value.setdefault('files',[])
    if any(item['path']=='config/identity-postgres.service' for item in files): raise ValueError("identity database service configuration already exists; preserve the owning catalog")
    files.append({'path':'config/identity-postgres.service','overwrite':False,'content':'[studio_identity_admin]\nhost=127.0.0.1\nport={port:postgres/http}\nuser=system\npassword={config:postgres.POSTGRES_PASSWORD}\ndbname=postgres\n'})
    return value


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--catalog',type=Path,required=True)
    parser.add_argument('--identity-archive',type=Path,required=True)
    parser.add_argument('--studio-origin',required=True)
    parser.add_argument('--identity-port',type=int,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    value=assemble(json.loads(args.catalog.read_text()),args.identity_archive,args.studio_origin,args.identity_port)
    with args.output.open('x') as output: json.dump(value,output,indent=2);output.write('\n')
    print(json.dumps({'status':'assembled','catalog':str(args.output),'identity_archive_sha256':value['profile']['artifacts']['zitadel']['sha256'],'services_added':['identity'],'native_runtime':'python3 (existing native installer interpreter)','credentials_created':False}))


if __name__=='__main__': main()
