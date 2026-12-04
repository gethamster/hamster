#!/usr/bin/env python3
"""Load installation-owned identity configuration, then exec the verified Studio binary."""
import json
import os
from pathlib import Path
import stat
import sys
import time

KEYS={"STUDIO_PUBLIC_ORIGIN","STUDIO_ZITADEL_API_URL","STUDIO_OIDC_ISSUER","STUDIO_ZITADEL_SERVICE_KEY_FILE","STUDIO_ZITADEL_SERVICE_TOKEN_FILE","STUDIO_OIDC_CLIENT_ID","STUDIO_ZITADEL_ORG_ID","STUDIO_ZITADEL_PROJECT_ID","STUDIO_IDENTITY_MODE","STUDIO_IDENTITY_SETUP_TOKEN_FILE","STUDIO_IDENTITY_ROLE_SYNC"}
KEYS.update({'SYSTEM_POLICY_IDENTITY_FILE', 'SYSTEM_OWNER_IDENTITY_FILE', 'SYSTEM_TOKEN_EXCHANGE_CLIENT_ID', 'SYSTEM_OWNER_SUBJECT', 'SYSTEM_SERVICE_IDENTITY_FILE', 'SYSTEM_SERVICE_AUDIENCE', 'SYSTEM_AGENT_SERVICE_SUBJECT', 'SYSTEM_STUDIO_IDENTITY_FILE', 'SYSTEM_TOKEN_EXCHANGE_CLIENT_SECRET_FILE', 'SYSTEM_RUNTIME_IDENTITY_FILE'})
KEYS.add("SYSTEM_SESSION_PRINCIPAL")


PREPARATION_KEYS={"STUDIO_DEPENDENCY_PYTHON", "STUDIO_DEPENDENCY_PREPARATION_URL", "STUDIO_DEPENDENCY_PREPARATION_TOKEN", "STUDIO_DEPENDENCY_PREPARATION_SCRIPT", "STUDIO_DEPENDENCY_RUNTIMES_JSON"}

def load(path, preparation=False):
    descriptor=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    with os.fdopen(descriptor) as source:
        metadata=os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o077 or metadata.st_nlink != 1 or metadata.st_uid != os.geteuid() or metadata.st_size > 65536:
            raise ValueError("installation identity configuration must be a bounded private regular file")
        value=json.load(source)
    if not isinstance(value,dict) or any(key not in (PREPARATION_KEYS if preparation else KEYS) or not isinstance(item,str) or not item or any(ord(c)<32 for c in item) for key,item in value.items()):
        raise ValueError("invalid installation identity environment")
    required={"STUDIO_ZITADEL_API_URL","STUDIO_OIDC_ISSUER","STUDIO_OIDC_CLIENT_ID","STUDIO_ZITADEL_ORG_ID","STUDIO_IDENTITY_MODE"}
    if not preparation and (not required.issubset(value) or ("STUDIO_ZITADEL_SERVICE_KEY_FILE" in value)==("STUDIO_ZITADEL_SERVICE_TOKEN_FILE" in value)):
        raise ValueError("dedicated identity configuration is incomplete")
    return value


def main():
    path=Path(os.environ["SYSTEM_IDENTITY_CONFIG_FILE"])
    if not path.is_absolute(): raise ValueError("installation identity configuration path must be absolute")
    parents=path.parents
    log=(parents[2] if len(parents)>2 else path.parent)/"identity.log"
    deadline=time.monotonic()+120
    while not path.exists():
        if time.monotonic()>=deadline: raise ValueError(f"dedicated identity provisioning did not complete; see {log}")
        time.sleep(.2)
    environment=os.environ.copy()
    environment.update(load(path))
    preparation=environment.pop("SYSTEM_DEPENDENCY_PREPARATION_CONFIG_FILE",None)
    if preparation:
        configured=Path(preparation)
        if not configured.is_absolute(): raise ValueError("preparation configuration path must be absolute")
        environment.update(load(configured, preparation=True))
    environment.pop("SYSTEM_IDENTITY_CONFIG_FILE",None)
    os.execve(sys.argv[1],sys.argv[1:],environment)


if __name__=="__main__": main()
