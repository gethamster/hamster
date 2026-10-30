#!/usr/bin/env python3
"""Read-only proof of one prepared headless dedicated identity installation."""
import argparse
import importlib.util
import json
from pathlib import Path

spec=importlib.util.spec_from_file_location("identity_run",Path(__file__).with_name("run.py"))
boot=importlib.util.module_from_spec(spec)
spec.loader.exec_module(boot)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir",required=True,type=Path)
    args=parser.parse_args()
    state=args.state_dir.resolve(strict=True)
    for name in ("installation.json","backend.json","runtime.json"):
        boot.private_file(state/name)
    installed=json.loads((state/"installation.json").read_text())
    backend=json.loads((state/"backend.json").read_text())
    settings=json.loads((state/"runtime.json").read_text())
    issuer=installed["issuer"]
    boot.PUBLIC_ISSUER=issuer
    boot.API_URL=backend["STUDIO_ZITADEL_API_URL"]
    discovery=boot.json_request(issuer,"/.well-known/openid-configuration")
    assert discovery["issuer"]==issuer,"issuer mismatch"
    assert "S256" in discovery.get("code_challenge_methods_supported",[]),"PKCE S256 missing"
    token=boot.service_token(issuer,state/"service-key.json",state)
    login=boot.json_request(issuer,"/v2/features/instance",token)["loginV2"]
    assert login["required"] and login.get("baseUri")==settings["studio_origin"],"custom Studio login mismatch"
    policy=boot.json_request(issuer,"/admin/v1/settings/oidc",token)["settings"]
    assert policy["accessTokenLifetime"]=="300s" and policy["idTokenLifetime"]=="300s","OIDC token lifetime mismatch"
    organization=boot.json_request(issuer,"/management/v1/orgs/me",token)["org"]["id"]
    assert organization==installed["org_id"],"wrong identity organization"
    apps=boot.json_request(issuer,f"/management/v1/projects/{installed['project_id']}/apps/_search",token,{"query":{"limit":100}})["result"]
    app=next(a for a in apps if a.get("oidcConfig",{}).get("clientId")==installed["client_id"])
    assert app["oidcConfig"]["redirectUris"]==[settings["studio_origin"]+"/auth/callback"],"wrong callback"
    try:
        boot.json_request(issuer,"/management/v1/orgs/me","invalid-fixture-token")
    except RuntimeError as error:
        assert "HTTP 401" in str(error),"invalid token must be unauthorized"
    else:
        raise AssertionError("invalid token was accepted")
    print(json.dumps({"status":"passed","issuer":issuer,"oidc_discovery":True,"service_account":True,
        "five_minute_tokens":True,"pkce_s256":True,"exact_browser_callback":True,"custom_login":True,"invalid_token_rejected":True,"node_runtime":False}))


if __name__=="__main__": main()
