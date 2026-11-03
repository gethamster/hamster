#!/usr/bin/env python3
"""Export bounded, metadata-only OpenShell health through a producer credential.

Private JSON: binary, gateway, config_home, state_home, signals_url, token_file.
Use --interval 60 for continuous observation, or omit it for one sample.
"""
import argparse
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import time
import urllib.request
import urllib.parse

parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('config',type=Path)
parser.add_argument('--interval',type=int,default=0)
a=parser.parse_args()
if a.interval and not 30<=a.interval<=3600:
    raise SystemExit('Observation interval must be 30-3600 seconds')
def private(path):
    path=Path(path)
    if path.is_symlink() or not path.is_file() or stat.S_IMODE(path.stat().st_mode)!=0o600:
        raise ValueError('Health probe inputs must be private regular files')
    return path.read_text()
c=json.loads(private(a.config))
url=urllib.parse.urlsplit(c['signals_url'])
if url.username or url.password or url.query or url.fragment or (url.scheme!='https' and not (url.scheme=='http' and url.hostname in ('localhost','127.0.0.1','::1'))):
    raise SystemExit('Use HTTPS or loopback Signals ingestion')
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self,request,fp,code,message,headers,newurl):
        return None
opener=urllib.request.build_opener(NoRedirect())
if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}',c['gateway']):
    raise SystemExit('Invalid gateway name')
token=private(c['token_file']).strip()
if not re.fullmatch(r'[A-Za-z0-9_-]{43}',token):
    raise SystemExit('Invalid producer token')
environment={**os.environ,'XDG_CONFIG_HOME':c['config_home'],'XDG_STATE_HOME':c['state_home']}
def cli(*args):
    result=subprocess.run([c['binary'],'--color','never','-g',c['gateway'],'sandbox',*args],env=environment,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,timeout=15)
    if result.returncode or len(result.stdout)>65536:
        raise RuntimeError('OpenShell health evidence unavailable')
    return result.stdout.decode()
def attribute(key,value):return {'key':key,'value':{'stringValue':str(value)}}
def observe():
    lines=cli('list').splitlines()[1:]
    if len(lines)>100:raise RuntimeError('OpenShell health listing exceeded its bound')
    logs=[]
    for line in lines:
        fields=line.split()
        if not fields:continue
        name,phase=fields[0],fields[-1]
        if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}',name):continue
        if phase not in ('Ready','Error'):continue
        attrs=[attribute('health.status','healthy' if phase=='Ready' else 'failed'),attribute('openshell.sandbox.name',name),attribute('openshell.phase',phase)]
        if phase=='Error':
            details=cli('get',name)
            condition=re.search(r'Ready: False \(([A-Za-z0-9_]+)\)',details)
            status=re.search(r'supervisor container exited with status ([0-9]+)',details)
            if condition:attrs.append(attribute('error.type',condition[1]))
            if status:attrs.append(attribute('process.exit.code',status[1]))
        logs.append({'timeUnixNano':str(time.time_ns()),'severityText':'INFO' if phase=='Ready' else 'ERROR','attributes':attrs})
    if logs:
        body={'resourceLogs':[{'resource':{'attributes':[attribute('service.name','openshell-workspace')]},'scopeLogs':[{'scope':{'name':'signals.openshell.health'},'logRecords':logs}]}]}
        request=urllib.request.Request(c['signals_url'].rstrip('/')+'/v1/logs',data=json.dumps(body).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+token})
        with opener.open(request,timeout=10) as response:
            if response.status!=200:raise RuntimeError('Health export not accepted')
    print(json.dumps({'observations':len(logs)}),flush=True)
while True:
    try:observe()
    except Exception:
        print('OpenShell health evidence unavailable; no recovery asserted',flush=True)
        if not a.interval:raise SystemExit(1)
    if not a.interval:break
    time.sleep(a.interval)
