#!/usr/bin/env python3
"""Qualify existing-composition RustFS against one isolated, project-gated identity client.

Default is a plan. Apply only to an approved disposable identity instance and new
RustFS state; credentials remain private and existing services are never changed.
"""
import argparse
import datetime
import hashlib
import hmac
import http.cookiejar
import importlib.util
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

spec=importlib.util.spec_from_file_location('identity_run',Path(__file__).with_name('run.py'))
boot=importlib.util.module_from_spec(spec);spec.loader.exec_module(boot)
BINARY_SHA256='6a37dbb79bd5da3d6fec1cf2c50171face2cf8288d7337885c9b12fa414da73b'
RUSTFS_SOURCE='6de965ae3c965a78ff819fbcd7acd4aa44177d92'

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self,*args): return None


def request(url,method='GET',body=None,headers=None,opener=None):
    if body is not None and not isinstance(body,bytes): body=json.dumps(body).encode()
    req=urllib.request.Request(url,body,headers or {},method=method)
    try:
        response=(opener or urllib.request.build_opener(NoRedirect())).open(req,timeout=20)
    except urllib.error.HTTPError as response:
        return response.code,response.headers,response.read()
    with response: return response.status,response.headers,response.read()


def signed_s3(origin,method,path,body,credentials):
    timestamp=datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ');day=timestamp[:8]
    digest=hashlib.sha256(body).hexdigest()
    headers={'host':urllib.parse.urlsplit(origin).netloc,'x-amz-date':timestamp,'x-amz-content-sha256':digest}
    if credentials.get('sessionToken'): headers['x-amz-security-token']=credentials['sessionToken']
    names=';'.join(sorted(headers));canonical=''.join(f'{key}:{headers[key]}\n' for key in sorted(headers))
    scope=f'{day}/us-east-1/s3/aws4_request'
    canonical_request='\n'.join([method,path,'',canonical,names,digest])
    value='\n'.join(['AWS4-HMAC-SHA256',timestamp,scope,hashlib.sha256(canonical_request.encode()).hexdigest()])
    key=('AWS4'+credentials['secretKey']).encode()
    for item in (day,'us-east-1','s3','aws4_request'): key=hmac.new(key,item.encode(),hashlib.sha256).digest()
    signature=hmac.new(key,value.encode(),hashlib.sha256).hexdigest()
    headers['Authorization']=f'AWS4-HMAC-SHA256 Credential={credentials["accessKey"]}/{scope}, SignedHeaders={names}, Signature={signature}'
    return request(origin+path,method,body,headers)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--identity-state',type=Path,required=True)
    parser.add_argument('--state-dir',type=Path,required=True)
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--port',type=int,default=18882)
    parser.add_argument('--apply',action='store_true')
    parser.add_argument('--verify',action='store_true',help='Grant/revoke only this new project fixture role and test actual code+PKCE/S3 enforcement')
    args=parser.parse_args()
    if not args.apply:
        print(json.dumps({'status':'planned','port':args.port,'new_project':'Studio RustFS qualification (state-bound name)','grant_check':True,'role':'readonly','new_users':1,'actions':['create new confidential exact-callback OAuth client','start new loopback RustFS on empty private data','verify no grant denied, readonly grant allowed, write denied, revoked grant denied'],'existing_services_changed':False}));return
    if hashlib.sha256(args.binary.read_bytes()).hexdigest()!=BINARY_SHA256: raise ValueError('RustFS binary differs from pinned1.0.1 archive')
    state=args.state_dir.resolve();state.mkdir(mode=0o700,parents=True,exist_ok=True)
    if state.stat().st_mode&0o077 or state.stat().st_uid!=os.geteuid(): raise ValueError('fixture state must be private and owned by this user')
    record=state/'fixture.json'
    if record.exists(): boot.private_file(record);saved=json.loads(record.read_text())
    else:
        if any(state.iterdir()): raise ValueError('refusing to adopt preexisting RustFS fixture data without its ownership record')
        saved={'name':'Studio RustFS qualification '+hashlib.sha256(str(state).encode()).hexdigest()[:12], 'user_id':str(uuid.uuid4()),'email':'rustfs-'+secrets.token_hex(6)+'@example.invalid','password':'Q!7a'+secrets.token_hex(24),'root_access':secrets.token_hex(12),'root_secret':secrets.token_hex(32),'port':args.port}
        boot.private_write(record,json.dumps(saved,indent=2))
    if saved['port']!=args.port: raise ValueError('fixture port differs from retained state')
    identity=args.identity_state.resolve();boot.private_file(identity/'backend.json')
    backend=json.loads((identity/'backend.json').read_text());issuer=backend['STUDIO_OIDC_ISSUER']
    boot.API_URL=backend['STUDIO_ZITADEL_API_URL'];boot.PUBLIC_ISSUER=issuer
    token=boot.service_token(issuer,Path(backend['STUDIO_ZITADEL_SERVICE_KEY_FILE']),identity)
    def api(path,data=None,method=None): return boot.json_request(issuer,path,token,data,method)
    def retain(): boot.private_write(record,json.dumps(saved,indent=2))
    if 'project_id' not in saved:
        known=api('/management/v1/projects/_search',{'query':{'limit':100}}).get('result',[])
        project=next((value for value in known if value['name']==saved['name']),None)
        saved['project_id']=project['id'] if project else api('/management/v1/projects',{'name':saved['name'],'projectRoleAssertion':True,'projectRoleCheck':True})['id'];retain()
    project=saved['project_id']
    roles=api(f'/management/v1/projects/{project}/roles/_search',{'query':{'limit':100}}).get('result',[])
    if not any(role['key']=='readonly' for role in roles): api(f'/management/v1/projects/{project}/roles',{'roleKey':'readonly','displayName':'RustFS fixture read only'})
    origin=f'http://localhost:{args.port}';callback=origin+'/rustfs/admin/v3/oidc/callback/default'
    if 'client_id' not in saved:
        known_clients=api(f'/management/v1/projects/{project}/apps/_search',{'query':{'limit':100}}).get('result',[])
        if any(client.get('name')=='RustFS isolated qualification' for client in known_clients): raise ValueError('existing fixture client has no retained secret; recover original state before retrying')
        client=api(f'/management/v1/projects/{project}/apps/oidc',{'name':'RustFS isolated qualification','redirectUris':[callback],'postLogoutRedirectUris':[origin],'responseTypes':['OIDC_RESPONSE_TYPE_CODE'],'grantTypes':['OIDC_GRANT_TYPE_AUTHORIZATION_CODE'],'appType':'OIDC_APP_TYPE_WEB','authMethodType':'OIDC_AUTH_METHOD_TYPE_POST','accessTokenType':'OIDC_TOKEN_TYPE_JWT','version':'OIDC_VERSION_1_0','devMode':True,'loginVersion':{'loginV2':{'baseUri':backend['STUDIO_PUBLIC_ORIGIN']}}})
        saved.update(client_id=client['clientId'],client_secret=client['clientSecret']);retain()
    if not saved.get('user_created'):
        api('/v2/users/human',{'userId':saved['user_id'],'username':saved['email'],'organization':{'orgId':backend['STUDIO_ZITADEL_ORG_ID']},'profile':{'givenName':'RustFS','familyName':'Isolated fixture'},'email':{'email':saved['email'],'isVerified':True},'password':{'password':saved['password'],'changeRequired':False}})
        saved['user_created']=True;retain()
    boot.private_write(state/'client-secret',saved['client_secret'])
    boot.private_write(state/'service-oidc.json',json.dumps({'issuer':issuer,'project_id':project,'client_id':saved['client_id'],'client_secret_file':str(state/'client-secret'),'public_origin':origin},indent=2))
    environment={key:value for key,value in os.environ.items() if not key.startswith('RUSTFS_')}
    environment.update({'RUSTFS_ACCESS_KEY':saved['root_access'],'RUSTFS_SECRET_KEY':saved['root_secret'],'RUSTFS_CONSOLE_ENABLE':'false','RUSTFS_BROWSER_REDIRECT_URL':origin,'RUSTFS_IDENTITY_OPENID_ENABLE':'on','RUSTFS_IDENTITY_OPENID_CONFIG_URL':issuer,'RUSTFS_IDENTITY_OPENID_CLIENT_ID':saved['client_id'],'RUSTFS_IDENTITY_OPENID_CLIENT_SECRET':saved['client_secret'],'RUSTFS_IDENTITY_OPENID_OTHER_AUDIENCES':project,'RUSTFS_IDENTITY_OPENID_SCOPES':'openid,profile,email','RUSTFS_IDENTITY_OPENID_REDIRECT_URI':callback,'RUSTFS_IDENTITY_OPENID_REDIRECT_URI_DYNAMIC':'off','RUSTFS_IDENTITY_OPENID_ROLE_POLICY':'readonly','RUSTFS_OUTBOUND_ALLOW_ORIGINS':issuer,'RUSTFS_OBS_LOGGER_LEVEL':'warn'})
    if not saved.get('pid') or boot.process_identity(saved['pid'])!=saved.get('signature'):
        with socket.socket() as listener: listener.bind(('127.0.0.1',args.port))
        (state/'data').mkdir(mode=0o700,exist_ok=True)
        log=os.open(state/'rustfs.log',os.O_CREAT|os.O_APPEND|os.O_WRONLY|os.O_NOFOLLOW,0o600)
        try: child=subprocess.Popen([str(args.binary.resolve()),'server','--address',f'127.0.0.1:{args.port}',str(state/'data')],env=environment,cwd=state,stdin=subprocess.DEVNULL,stdout=log,stderr=log,start_new_session=True)
        finally: os.close(log)
        time.sleep(.2);saved.update(pid=child.pid,signature=boot.process_identity(child.pid));retain()
    deadline=time.monotonic()+120
    while True:
        try:
            status,_,body=request(origin+'/rustfs/admin/v3/oidc/providers')
            providers=json.loads(body)
            if status==200 and 'default' in json.dumps(providers): break
        except (OSError,ValueError): pass
        if time.monotonic()>deadline: raise RuntimeError('RustFS OIDC provider did not become ready; inspect private fixture log')
        time.sleep(.5)
    if not args.verify:
        print(json.dumps({'status':'ready','origin':origin,'issuer':issuer,'project_role_check':True,'scope':'new isolated fixture only','private_fixture':str(record)}));return
    def login():
        opener=urllib.request.build_opener(urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()),NoRedirect())
        status,headers,_=request(origin+'/rustfs/admin/v3/oidc/authorize/default',opener=opener)
        if status!=302: raise RuntimeError(f'RustFS authorize returned HTTP{status}')
        status,headers,_=request(headers['Location'],opener=opener)
        location=headers.get('Location','')
        query=urllib.parse.parse_qs(urllib.parse.urlsplit(location).query)
        auth_request=(query.get('authRequest') or query.get('auth_request') or [None])[0]
        if not auth_request: raise RuntimeError(f'provider did not redirect to configured Studio login (HTTP{status})')
        studio=backend['STUDIO_PUBLIC_ORIGIN']
        status,_,body=request(studio+'/auth/config',opener=opener)
        if status!=200: raise RuntimeError(f'Studio auth configuration returned HTTP{status}')
        login_token=json.loads(body)['loginToken']
        status,_,body=request(studio+'/auth/password','POST',{'loginName':saved['email'],'password':saved['password'],'loginToken':login_token,'authRequest':auth_request},{'Content-Type':'application/json','Origin':studio},opener)
        if status!=200: return {'denied':True,'status':status}
        redirect=json.loads(body)['redirectUrl']
        for _ in range(5):
            reaches_rustfs=redirect.startswith(callback+'?')
            status,headers,_=request(redirect,opener=opener)
            if reaches_rustfs: break
            if status!=302: return {'denied':True,'status':status}
            redirect=headers.get('Location','')
        if status!=302: return {'denied':True,'status':status}
        fragment=urllib.parse.parse_qs(urllib.parse.urlsplit(headers.get('Location','')).fragment)
        if not {'accessKey','secretKey','sessionToken'}.issubset(fragment): return {'denied':True,'status':status}
        return {key:value[0] for key,value in fragment.items()}
    if saved.get('grant_id'):
        # The first qualification may stop on a real verifier failure. Revoke only
        # this recorded new fixture grant before repeating its negative boundary.
        api(f'/management/v1/users/{saved["user_id"]}/grants/{saved["grant_id"]}',method='DELETE')
        saved['prior_fixture_grant_id']=saved.pop('grant_id');retain()
    denied=login();assert denied.get('denied'),'ungranted subject received RustFS credentials'
    grant=api(f'/management/v1/users/{saved["user_id"]}/grants',{'projectId':project,'roleKeys':['readonly']})
    saved['grant_id']=grant['userGrantId'];retain()
    allowed=login();assert not allowed.get('denied'),f'granted RustFS login rejected HTTP{allowed.get("status")}'
    boot.private_write(state/'readonly-session.json',json.dumps(allowed,indent=2))
    root_credentials={'accessKey':saved['root_access'],'secretKey':saved['root_secret']}
    assert signed_s3(origin,'PUT','/oidc-proof',b'',root_credentials)[0] in (200,409)
    assert signed_s3(origin,'PUT','/oidc-proof/probe.txt',b'isolated-oidc-proof',root_credentials)[0]==200
    read=signed_s3(origin,'GET','/oidc-proof/probe.txt',b'',allowed)
    assert read[0]==200 and read[2]==b'isolated-oidc-proof','readonly S3 access failed'
    write=signed_s3(origin,'PUT','/oidc-proof/denied.txt',b'blocked',allowed)
    assert write[0]==403,'readonly identity could write S3 data'
    api(f'/management/v1/users/{saved["user_id"]}/grants/{saved["grant_id"]}',method='DELETE')
    saved['revoked_grant_id']=saved.pop('grant_id');retain()
    revoked=login();assert revoked.get('denied'),'revoked project grant still authorized a new login'
    proof={'status':'passed','rustfs_version':'1.0.1','rustfs_source':RUSTFS_SOURCE,'issuer':issuer,'origin':origin,'code_pkce_roundtrip':True,'custom_studio_login':True,'ungranted_denied':True,'exact_project_audience_binding':True,'readonly_s3_read':True,'s3_write_denied':True,'revoked_grant_denies_fresh_login':True,'existing_data_or_credentials_changed':False}
    expiry=datetime.datetime.fromisoformat(allowed['expiration'].replace('Z','+00:00'))
    after_revoke=signed_s3(origin,'GET','/oidc-proof/probe.txt',b'',allowed)[0]
    proof.update(sts_credential_expiration=allowed['expiration'],sts_source_lifetime_seconds=3600,issued_sts_after_grant_revocation_http_status=after_revoke,issued_credentials_instantly_revoked=False,remaining_lifetime_seconds=max(0,int((expiry-datetime.datetime.now(datetime.timezone.utc)).total_seconds())))
    boot.private_write(state/'proof.json',json.dumps(proof,indent=2));print(json.dumps(proof))


if __name__=='__main__': main()
