#!/usr/bin/env python3
"""Issue separate producer credentials and private standard OTLP environments.

Input (mode 0600): signals_url, token, tenant_id, project_id, environment.
Pass --output to an installation-owned private directory. Existing credentials
are retained and verified; their secrets are never printed or returned again.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import urllib.parse
import urllib.request

parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('config',type=Path)
parser.add_argument('--output',type=Path,required=True)
a=parser.parse_args()
if a.config.is_symlink() or stat.S_IMODE(a.config.stat().st_mode)!=0o600:
    raise SystemExit('Configuration must be a regular mode-0600 file')
c=json.loads(a.config.read_text())
u=urllib.parse.urlsplit(c['signals_url'])
if u.username or u.password or u.query or u.fragment or (u.scheme!='https' and not(u.scheme=='http' and u.hostname in ('127.0.0.1','localhost','::1'))):
    raise SystemExit('Use HTTPS or the private loopback Signals origin')
a.output.mkdir(parents=True,exist_ok=True,mode=0o700)
if a.output.is_symlink() or stat.S_IMODE(a.output.stat().st_mode)!=0o700:
    raise SystemExit('Output must be an installation-owned mode-0700 directory')
origin=c['signals_url'].rstrip('/')
def call(path,body=None,key=None):
    headers={'Authorization':'Bearer '+c['token'],'X-Tenant-ID':c['tenant_id'],'Content-Type':'application/json'}
    if key:headers['Idempotency-Key']=key
    r=urllib.request.Request(origin+path,data=None if body is None else json.dumps(body,separators=(',',':')).encode(),headers=headers)
    with urllib.request.urlopen(r,timeout=15) as response:return json.load(response)
def write_private(path,text):
    fd=os.open(path,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600)
    with os.fdopen(fd,'w') as out:out.write(text)
records=[]
for name,scope in [('system','system'),('studio','system'),('studio-inference','inference'),('system-agent','system'),('system-agent-inference','inference'),('model-broker','system'),('model-broker-inference','inference'),('openshell','system'),('sandbox-access','system'),('sandbox-preview','system'),('delivery','system'),('releases','system'),('signals','system')]:
    if c.get('thread_id'):
        source_identity='/'.join([c['tenant_id'],c['project_id'],scope,c['environment']])
        call('/v1/telemetry/sources',{'project_id':c['project_id'],'scope':scope,'environment':c['environment'],'thread_id':c['thread_id']},'source-'+hashlib.sha256(source_identity.encode()).hexdigest())
    folder=a.output/name;folder.mkdir(mode=0o700,exist_ok=True)
    token_file=folder/'token';record_file=folder/'credential.json';env_file=folder/'environment'
    if record_file.exists():
        if record_file.is_symlink() or token_file.is_symlink() or stat.S_IMODE(token_file.stat().st_mode)!=0o600:
            raise SystemExit('Existing producer credential is not private')
        saved=json.loads(record_file.read_text());record=call('/v1/telemetry/credentials/'+saved['id'])
        record_scope='system' if record.get('scope')=='delivery' else record.get('scope')
        if record.get('revoked_at') or record_scope!=scope or any(record.get(key)!=value for key,value in [('tenant_id',c['tenant_id']),('project_id',c['project_id']),('environment',c['environment'])]):
            raise SystemExit('Existing producer credential was revoked or changed scope')
    else:
        identity='/'.join([str(a.output.resolve()),c['tenant_id'],c['project_id'],c['environment'],name])
        record=call('/v1/telemetry/credentials',{'project_id':c['project_id'],'scope':scope,'environment':c['environment'],'name':name},'producer-'+hashlib.sha256(identity.encode()).hexdigest())
        token=record.pop('token',None)
        if not token:raise SystemExit('Credential was already issued; restore its retained private token')
        write_private(token_file,token)
        write_private(record_file,json.dumps(record))
    if not env_file.exists():
        token=token_file.read_text().strip()
        protocol='grpc' if name=='openshell' else 'http/protobuf'
        text='\n'.join(['OTEL_EXPORTER_OTLP_ENDPOINT='+origin,'OTEL_EXPORTER_OTLP_PROTOCOL='+protocol,'OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20'+token,'OTEL_SERVICE_NAME='+name,'SYSTEM_TELEMETRY_TOKEN_FILE='+str(token_file.resolve())])+'\n'
        write_private(env_file,text)
    records.append({'producer':name,'credential_id':record['id'],'environment_file':str(env_file)})
print(json.dumps({'producers':records}))
