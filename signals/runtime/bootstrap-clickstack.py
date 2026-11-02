#!/usr/bin/env python3
"""Provision one private ClickStack scope using an operator-owned mode-0600 config.

The input supplies origin, email, password, tenant_id, project_id, scope,
environment, thread_id, clickhouse_host, reader_user and reader_password.
The reader must first be provisioned with `signals provision-reader`.
Writes mode-0600 ClickStack scope configuration; never prints credentials.
"""
import argparse
import http.cookiejar
import json
import os
from pathlib import Path
import stat
import urllib.request
import urllib.parse
import urllib.error

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('config', type=Path)
parser.add_argument('--output', type=Path, required=True)
args = parser.parse_args()
if not stat.S_ISREG(args.config.stat().st_mode) or stat.S_IMODE(args.config.stat().st_mode) != 0o600:
    raise SystemExit('Configuration must be a regular mode-0600 file')
c = json.loads(args.config.read_text())
origin = c['origin'].rstrip('/')
u = urllib.parse.urlsplit(origin)
if u.scheme not in ('http', 'https') or not u.hostname or u.username or u.password or u.query or u.fragment or u.path:
    raise SystemExit('Invalid private ClickStack origin')
jar = http.cookiejar.CookieJar()
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, message, headers, newurl):
        return None
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar), NoRedirect())
def call(path, body=None, method=None):
    request = urllib.request.Request(origin + path, data=None if body is None else json.dumps(body).encode(), headers={'Content-Type': 'application/json'}, method=method)
    try:
        response = opener.open(request, timeout=20)
    except urllib.error.HTTPError as error:
        if error.code == 303 and path in ('/login/password', '/register/password'):
            return None
        raise
    with response:
        data = response.read(4 * 1024 * 1024 + 1)
        if len(data) > 4 * 1024 * 1024:
            raise RuntimeError('ClickStack response exceeded bound')
        return json.loads(data) if data else None
if not call('/installation')['isTeamExisting']:
    call('/register/password', {'email': c['email'], 'password': c['password'], 'confirmPassword': c['password']})
else:
    call('/login/password', {'email': c['email'], 'password': c['password']})
me = call('/me')
name = '/'.join(c[key] for key in ('tenant_id', 'project_id', 'scope', 'environment'))
import hashlib
identity = json.dumps([c[key] for key in ('tenant_id','project_id','scope','environment')], separators=(',', ':')).encode()
database = 'signals_' + hashlib.sha256(identity).hexdigest()[:24]
if c['reader_user'] != database + '_reader':
    raise SystemExit('Reader identity must belong exclusively to this telemetry scope')
connections = call('/connections')
connection = next((x for x in connections if x['name'] == name), None)
if connection is None:
    connection = call('/connections', {'name': name, 'host': c['clickhouse_host'], 'username': c['reader_user'], 'password': c['reader_password']})
connection_id = connection.get('id', connection.get('_id'))
if connection.get('username') not in (None, c['reader_user']):
    call('/connections/' + connection_id, {'id':connection_id,'name':name,'host':c['clickhouse_host'],'username':c['reader_user'],'password':c['reader_password']}, method='PUT')

import hashlib
identity = json.dumps([c[key] for key in ('tenant_id','project_id','scope','environment')], separators=(',', ':')).encode()
database = 'signals_' + hashlib.sha256(identity).hexdigest()[:24]
if c['reader_user'] != database + '_reader':
    raise SystemExit('Reader identity must belong exclusively to this telemetry scope')
sources = call('/sources')
ids = {}
for kind, table in [('trace', 'otel_traces'), ('log', 'otel_logs')]:
    source_name = name + '/' + kind
    source = next((x for x in sources if x['name'] == source_name), None)
    if source is None:
        body = {'name':source_name,'kind':kind,'connection':connection_id,'from':{'databaseName':database,'tableName':table},'timestampValueExpression':'Timestamp','defaultTableSelectExpression':'Timestamp,ServiceName','serviceNameExpression':'ServiceName','traceIdExpression':'TraceId'}
        if kind == 'trace':
            body.update(durationExpression='Duration',spanIdExpression='SpanId',parentSpanIdExpression='ParentSpanId',spanNameExpression='SpanName',spanKindExpression='SpanKind')
        else:
            body.update(bodyExpression='Body',severityTextExpression='SeverityText')
        source = call('/sources', body)
    ids[kind] = source.get('id', source.get('_id'))
scope = {key:c[key] for key in ('tenant_id','project_id','scope','environment','thread_id')}
scope['host_header'] = urllib.parse.urlsplit(origin).netloc
scope.update(url=c.get('runtime_origin', origin).rstrip('/') + '/mcp', token=me['accessKey'], trace_source_id=ids['trace'], log_source_id=ids['log'])
args.output.parent.mkdir(parents=True, exist_ok=True)
fd = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd,'w') as output:
    json.dump([scope],output)
os.chmod(args.output,0o600)
print('Provisioned scoped ClickStack sources; private configuration saved')
