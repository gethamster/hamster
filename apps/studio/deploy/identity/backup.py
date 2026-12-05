#!/usr/bin/env python3
"""Back up one owned identity database and its required keys without resetting data."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tarfile

spec=importlib.util.spec_from_file_location("identity_run",Path(__file__).with_name("run.py"))
boot=importlib.util.module_from_spec(spec)
spec.loader.exec_module(boot)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True,help="New private .tar file; never overwrites")
    parser.add_argument("--postgres-admin-user",default="postgres")
    parser.add_argument("--pg-dump",default="pg_dump")
    parser.add_argument("--postgres-service-file",type=Path)
    args=parser.parse_args()
    state=args.state_dir.resolve(strict=True)
    settings=state/"runtime.json"
    boot.private_file(settings)
    saved=json.loads(settings.read_text())
    if not boot.IDENTIFIER.fullmatch(saved["database"]): raise ValueError("invalid owned identity database")
    environment=os.environ.copy()
    if saved.get("postgres_container"):
        command=["docker","exec",saved["postgres_container"],"pg_dump","-Fc","-U",args.postgres_admin_user,"-d",saved["database"]]
    else:
        if not args.postgres_service_file: parser.error("native backup requires the private PostgreSQL service file")
        boot.private_file(args.postgres_service_file)
        environment.update(PGSERVICEFILE=str(args.postgres_service_file),PGSERVICE="studio_identity_admin")
        command=[args.pg_dump,"-Fc","-d",saved["database"]]
    output=args.output.absolute()
    descriptor=os.open(output,os.O_CREAT|os.O_EXCL|os.O_WRONLY|os.O_NOFOLLOW,0o600)
    dump=state/".identity-backup.dump"
    dump_descriptor=os.open(dump,os.O_CREAT|os.O_EXCL|os.O_WRONLY|os.O_NOFOLLOW,0o600)
    try:
        with os.fdopen(dump_descriptor,"wb") as destination:
            result=subprocess.run(command,stdout=destination,stderr=subprocess.PIPE,env=environment)
            if result.returncode: raise RuntimeError("identity pg_dump failed; no credentials are printed")
        with os.fdopen(descriptor,"wb") as destination, tarfile.open(fileobj=destination,mode="w") as archive:
            for name in ("runtime.json","identity.env","service-key.json","setup-token","installation.json","backend.env","backend.json","service-principals.json","studio-client-secret","runtime-client-secret","sandbox-owner-client-secret","network-policy-client-secret","studio-identity.json","runtime-identity.json","sandbox-owner-identity.json","network-policy-identity.json","api-client.json","api-client-secret","exchange-client.json","exchange-client-secret","ed25519-key.json","signing-key.json"):
                file=state/name
                if file.exists():
                    boot.private_file(file)
                    archive.add(file,arcname=name,recursive=False)
            archive.add(dump,arcname="identity.dump",recursive=False)
    except BaseException:
        output.unlink(missing_ok=True)
        raise
    finally:
        dump.unlink(missing_ok=True)
    print(json.dumps({"status":"backed_up","archive":str(output),"sha256":hashlib.sha256(output.read_bytes()).hexdigest(),"database":saved["database"]}))


if __name__=="__main__": main()
