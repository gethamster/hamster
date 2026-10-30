#!/usr/bin/env python3
"""Attach a prepared headless identity service to one existing Studio deployment.

Bootstrap credentials remain in Kubernetes Secrets. This command only changes
the owning Studio deployment and its reverse proxy, in an explicit GKE context.
"""
import argparse
import json
import os
import re
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    parser.add_argument("--context", required=True)
    parser.add_argument("--account", required=True)
    parser.add_argument("--namespace", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--health-check", help="Existing global HTTP health check to move to /health")
    parser.add_argument("--runtime-secret", default="studio-single-env")
    parser.add_argument("--identity-secret", default="studio-identity-client")
    parser.add_argument("--apply", action="store_true", help="Apply the reviewed deployment and routing changes")
    args = parser.parse_args()
    if not args.context.startswith(f"gke_{args.project}_"):
        parser.error("context must belong to the explicit project")
    if not re.fullmatch(r"[^\s@]+@sha256:[a-f0-9]{64}", args.image):
        parser.error("Studio image must be pinned by digest")
    environment = os.environ | {"CLOUDSDK_CORE_ACCOUNT": args.account}
    command = ["kubectl", "--context", args.context, "--namespace", args.namespace]

    def run(*parts, payload=None):
        return subprocess.check_output(
            command + list(parts),
            input=json.dumps(payload).encode() if payload is not None else None,
            env=environment,
        )

    current = json.loads(run("get", "deployment", "studio", "-o", "json"))
    runtime = json.loads(run("get", "secret", args.runtime_secret, "-o", "json"))
    identity = json.loads(run("get", "secret", args.identity_secret, "-o", "json"))
    required = {"DATABASE_URL", "STUDIO_PUBLIC_ORIGIN", "STUDIO_OIDC_ISSUER", "STUDIO_ZITADEL_API_URL", "STUDIO_ZITADEL_SERVICE_KEY_FILE", "STUDIO_OIDC_CLIENT_ID", "STUDIO_ZITADEL_ORG_ID", "STUDIO_IDENTITY_SETUP_TOKEN_FILE"}
    if not required.issubset(runtime.get("data", {})):
        parser.error("runtime secret does not contain the prepared identity configuration")
    if not {"service-key.json", "setup-token"}.issubset(identity.get("data", {})):
        parser.error("identity secret requires service-key.json and setup-token")
    spec = current["spec"]["template"]["spec"]
    containers = spec["containers"]
    if not any(c["name"] == "identity" for c in containers):
        parser.error("headless identity sidecar has not been bootstrapped")
    studio = next(c for c in containers if c["name"] == "studio")
    studio["image"] = args.image
    studio["env"] = [
        {"name": name, "valueFrom": {"secretKeyRef": {"name": args.runtime_secret, "key": name}}}
        for name in sorted(runtime["data"])
    ]
    studio["volumeMounts"] = [m for m in studio.get("volumeMounts", []) if m["name"] != "identity-client"] + [
        {"name": "identity-client", "mountPath": "/etc/identity-client", "readOnly": True}
    ]
    studio["readinessProbe"] = {"httpGet": {"path": "/healthz", "port": 8080}, "periodSeconds": 5}
    studio["startupProbe"] = {"httpGet": {"path": "/healthz", "port": 8080}, "periodSeconds": 5, "failureThreshold": 60}
    volumes = [v for v in spec.get("volumes", []) if v["name"] != "identity-client"] + [
        {"name": "identity-client", "secret": {"secretName": args.identity_secret, "defaultMode": 0o440}}
    ]
    servers = []
    for listener in ("listen 8081;", "listen 8443 ssl;"):
        tls = "ssl_certificate /etc/nginx/tls/tls.crt; ssl_certificate_key /etc/nginx/tls/tls.key; ssl_protocols TLSv1.2 TLSv1.3;" if "ssl" in listener else ""
        internal = "" if "ssl" in listener else "location ~ ^/internal(?:/|$) { return 404; }"
        servers.append("""server {
  LISTENER
  server_name _;
  TLS
  client_max_body_size 128m;
  INTERNAL
  location = /.well-known/openid-configuration {
    proxy_pass http://127.0.0.1:8090;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto https;
  }
  location ~ ^/(oauth/v2|oidc/v1|idps)(/|$) {
    proxy_pass http://127.0.0.1:8090;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto https;
  }
  location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto https;
    proxy_read_timeout 3600s;
    proxy_buffering off;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $connection_upgrade;
  }
}""".replace("LISTENER", listener).replace("TLS", tls).replace("INTERNAL", internal))
    config = 'map $http_upgrade $connection_upgrade { default upgrade; "" close; }\n' + "\n".join(servers)
    if not args.apply:
        print(json.dumps({"status":"planned","project":args.project,"context":args.context,"namespace":args.namespace,"image":args.image,"actions":["update prepared Studio image/private Secret mounts","route public discovery/OAuth/provider callbacks to private sidecar","preserve internal and TLS listeners","wait for deployment readiness"],"health_check":args.health_check,"proxy_config":config},indent=2))
        return
    if args.health_check:
        subprocess.run([
            "gcloud", "compute", "health-checks", "update", "http", args.health_check,
            "--global", f"--project={args.project}", f"--account={args.account}",
            "--request-path=/health", "--port=8081", "--quiet",
        ], env=environment, check=True)
    run("apply", "-f", "-", payload={"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "studio-proxy", "namespace": args.namespace}, "data": {"default.conf": config}})
    run("patch", "deployment", "studio", "--type=merge", "--patch", json.dumps({"spec": {"template": {"spec": {"containers": containers, "volumes": volumes}}}}))
    subprocess.run(command + ["rollout", "status", "deployment/studio", "--timeout=300s"], env=environment, check=True)
    print("Single-tenant Studio and headless identity deployed.")


if __name__ == "__main__":
    main()
