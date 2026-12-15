#!/usr/bin/env python3
"""Run headless ZITADEL against a separate DB on an existing local PostgreSQL container.

All generated credentials and runtime state go to --state-dir outside the checkout.
No Node server, Redis, or proxy is started. Re-running reuses the identity database,
master key, instance, service key, project and OAuth client.
"""
from __future__ import annotations
import argparse
import base64
import hashlib
import fcntl
import stat
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import socket
import http.client
import signal
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

# The Docker runtime pins this exact build. The public repository serves it to anyone,
# including a delivery sandbox with no registry credentials; SYSTEM_DEV_ZITADEL_REPOSITORY
# names another repository that serves the same digest.
DEFAULT_IMAGE_REPOSITORY = "ghcr.io/gethamster/zitadel"
IMAGE_DIGEST = "sha256:b4d26fd8917094311f84826c3a0e61aed1ed2b3c9c53ece8325944d013c29682"
IMAGE_REPOSITORY = re.compile(r"^[a-z0-9][a-z0-9.-]*(:[0-9]+)?(/[a-z0-9][a-z0-9._-]*)+$")


def identity_pin() -> tuple[str, str]:
    """The identity build this launcher serves: (version, upstream commit).

    build-native.py holds the one pin. In the repository it is read from there; a native
    archive carries no build recipe, so build-native.py writes the pin beside this file
    (bin/identity-pin.json) when it builds the archive."""
    here = Path(__file__).resolve()
    recipe = here.with_name("build-native.py")
    if recipe.is_file():
        import importlib.util
        spec = importlib.util.spec_from_file_location("identity_build_recipe", recipe)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module.VERSION, module.REVISION
    pin = json.loads(here.with_name("identity-pin.json").read_text())
    return pin["version"], pin["revision"]


VERSION, REVISION = identity_pin()
IDENTIFIER = re.compile(r"^[a-z][a-z0-9_]{0,47}$")
API_URL = None
PUBLIC_ISSUER = None
PASSWORD_POLICY = {"minLength": "12", "hasUppercase": False, "hasLowercase": False, "hasNumber": False, "hasSymbol": False}


def reconcile_password_policy(issuer: str, token: str) -> None:
    current = json_request(issuer, "/admin/v1/policies/password/complexity", token)["policy"]
    if str(current.get("minLength")) != PASSWORD_POLICY["minLength"] or any(current.get(field, False) is not value for field, value in PASSWORD_POLICY.items() if field != "minLength"):
        json_request(issuer, "/admin/v1/policies/password/complexity", token, PASSWORD_POLICY, "PUT")


def image() -> str:
    """The pinned Zitadel image, from SYSTEM_DEV_ZITADEL_REPOSITORY or the public repository."""
    repository = os.environ.get("SYSTEM_DEV_ZITADEL_REPOSITORY") or DEFAULT_IMAGE_REPOSITORY
    if not IMAGE_REPOSITORY.match(repository):
        raise ValueError("SYSTEM_DEV_ZITADEL_REPOSITORY must name the registry repository that "
                         "serves the pinned Zitadel image (see .env.example)")
    return f"{repository}@{IMAGE_DIGEST}"


def run(*args: str, input: bytes | None = None, check: bool = True) -> str:
    result = subprocess.run(args, input=input, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
    if check and result.returncode:
        # Provider/container output can contain credentials. Keep it off stdout.
        raise RuntimeError(f"{args[0]} {args[1] if len(args)>1 else ''} failed (exit {result.returncode})")
    return result.stdout.decode().strip()


def private_file(path: Path) -> None:
    metadata = path.lstat()
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o077 or metadata.st_nlink != 1 or metadata.st_uid != os.geteuid():
        raise ValueError("identity state requires private regular files owned by this user")


def private_write(path: Path, content: str) -> None:
    if path.exists() or path.is_symlink():
        private_file(path)
    # During an update two launchers share this state, so a reader sees the previous
    # file or the new one, never a partly written one.
    descriptor, name = tempfile.mkstemp(prefix="." + path.name + ".", dir=path.parent)
    try:
        with os.fdopen(descriptor, "w") as output:
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.replace(name, path)
    except BaseException:
        Path(name).unlink(missing_ok=True)
        raise


def canonical_origin(text: str) -> urllib.parse.ParseResult:
    origin = urllib.parse.urlparse(text)
    if origin.scheme not in ("http", "https") or not origin.hostname or origin.path or origin.params or origin.query or origin.fragment or origin.username or origin.password:
        raise ValueError("identity and Studio URLs must be canonical HTTP(S) origins")
    if origin.scheme == "http" and origin.hostname not in ("localhost", "127.0.0.1", "::1"):
        raise ValueError("plain HTTP is only supported on loopback")
    if origin.port == {"http": 80, "https": 443}[origin.scheme]:
        raise ValueError("canonical origins omit the default port")
    return origin


def service_transport_origin(native: bool, issuer: urllib.parse.ParseResult, port: int) -> str | None:
    """Where this host's services reach the identity service, when not at the issuer.

    A native identity service listens only on this host's loopback, and the services
    that read its identity files run on the same host. With a public HTTPS issuer their
    requests would otherwise leave the host and return through the public route. A
    loopback issuer is already the direct route, and a container installation's
    services may not share this host's loopback, so both keep the issuer address.
    """
    return f"http://127.0.0.1:{port}" if native and issuer.scheme == "https" else None


def action_manifest(args) -> dict:
    return {"status": "planned", "runtime": "native" if args.native_binary else "docker",
        "state_dir": str(args.state_dir.expanduser().absolute()), "issuer": args.issuer or f"http://localhost:{args.port}",
        "database": args.database, "role": args.role, "image": image() if not args.native_binary else None,
        "approval_required": ["create and retain identity database login credential, master key and service signing key",
            "create dedicated identity database and role only when absent; refuse foreign ownership",
            "initialize Zitadel identity schemas and instance", "grant the Studio service account IAM_OWNER, IAM_LOGIN_CLIENT and IAM_ADMIN_IMPERSONATOR",
            "set custom Studio LoginV2 routes and five-minute OIDC access/ID-token lifetimes",
            "set the default password policy to 12 characters without character-class requirements",
            "create or reconcile the Studio PKCE browser OAuth client and setup capability",
            "register separate Studio, runtime and sandbox-owner principals with private credentials",
            "register API introspection and agent exchange clients; preserve installed signing keys and use RSA-4096 for new installations",
            "enable token-exchange impersonation for registered agents while preserving existing instance login policy"],
        "preserves": ["Studio database", "existing identity database and role", "master key", "service key", "users", "sessions", "client IDs"],
        "apply_command": "Repeat this command with --apply only after reviewing these credential and access changes."}


def process_identity(pid: int) -> str:
    return run("ps", "-p", str(pid), "-o", "lstart=", "-o", "command=", check=False)


def native_start(args, state: Path, environment: dict, initialized: bool) -> dict:
    """Start the verified native provider and return the process this launcher owns.

    Under a lifecycle owner (--foreground) every launcher starts and owns its own
    process: an update runs the next launcher beside the serving one, and both
    providers share the port, so neither reuses nor refuses the other's process.
    A one-off launch reuses the recorded process instead."""
    binary = args.native_binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("native Zitadel executable is missing")
    fingerprint = hashlib.sha256(binary.read_bytes()).hexdigest()
    receipt = json.loads((binary.parent.parent / "identity-build.json").read_text())
    if receipt.get("binarySha256") != fingerprint or receipt.get("loopbackOnly") is not True or receipt.get("upstreamCommit") != REVISION:
        raise ValueError("native identity requires the verified loopback-only build receipt; stock upstream binaries bind all interfaces")
    record = state / "native-process.json"
    if not getattr(args, "foreground", False) and record.exists():
        private_file(record)
        previous = json.loads(record.read_text())
        if process_identity(previous["pid"]) == previous["signature"]:
            if previous["sha256"] != fingerprint:
                raise ValueError("stop the recorded identity process through its lifecycle owner before upgrading")
            return previous
    # The package/native service owner runs this same pinned binary; no Docker dependency.
    command = [str(binary), "start-from-setup" if initialized else "start-from-init", "--masterkeyFromEnv", "--tlsMode", "external" if environment["ZITADEL_EXTERNALSECURE"] == "true" else "disabled"]
    clean = {key: value for key, value in os.environ.items() if not key.startswith("ZITADEL_")}
    log = os.open(state / "identity.log", os.O_CREAT | os.O_APPEND | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
    try:
        child = subprocess.Popen(command, env=clean | environment, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=not getattr(args, "foreground", False))
    finally:
        os.close(log)
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        signature = process_identity(child.pid)
        if signature:
            owned = {"pid": child.pid, "signature": signature, "sha256": fingerprint, "binary": str(binary)}
            if not getattr(args, "foreground", False):
                private_write(record, json.dumps(owned))
            return owned
        if child.poll() is not None:
            break
        time.sleep(.1)
    raise RuntimeError(f"native identity failed to start; see {state / 'identity.log'}")


def json_request(base: str, path: str, token: str | None = None, data=None, method=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    if API_URL and base == PUBLIC_ISSUER:
        headers["Host"] = urllib.parse.urlparse(base).netloc
        base = API_URL
    request = urllib.request.Request(base + path, json.dumps(data).encode() if data is not None else None, headers, method=method)
    attempts = 5 if (method or ("POST" if data is not None else "GET")) in ("GET", "PUT") else 1
    for attempt in range(attempts):
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                raw = response.read()
                return json.loads(raw) if raw else {}
        except urllib.error.HTTPError as error:
            if error.code == 503 and attempt + 1 < attempts:
                time.sleep(2 ** attempt)
                continue
            raise RuntimeError(f"Identity API {path} returned HTTP {error.code}") from None


def service_token(issuer: str, key_file: Path, state: Path) -> str:
    private_file(key_file)
    key = json.loads(key_file.read_text())
    now = int(time.time())
    encode = lambda value: base64.urlsafe_b64encode(json.dumps(value, separators=(",", ":")).encode()).rstrip(b"=")
    assertion = encode({"alg": "RS256", "kid": key["keyId"], "typ": "JWT"}) + b"." + encode({"iss": key["userId"], "sub": key["userId"], "aud": issuer, "iat": now, "exp": now + 60})
    import tempfile
    descriptor, pem_name = tempfile.mkstemp(prefix=".assertion-", dir=state)
    pem = Path(pem_name)
    try:
        with os.fdopen(descriptor, "w") as output:
            output.write(key["key"])
        signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", str(pem)], input=assertion, stderr=subprocess.DEVNULL)
    finally:
        pem.unlink(missing_ok=True)
    jwt = (assertion + b"." + base64.urlsafe_b64encode(signature).rstrip(b"=")).decode()
    body = urllib.parse.urlencode({"grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer", "assertion": jwt, "scope": "openid urn:zitadel:iam:org:project:id:zitadel:aud"}).encode()
    request = urllib.request.Request((API_URL or issuer) + "/oauth/v2/token", body, {"Content-Type": "application/x-www-form-urlencoded", "Host": urllib.parse.urlparse(issuer).netloc})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)["access_token"]


def postgres(args, sql: str) -> str:
    if args.native_binary:
        private_file(args.postgres_admin_service_file)
        environment = os.environ | {"PGSERVICEFILE": str(args.postgres_admin_service_file), "PGSERVICE": "studio_identity_admin"}
        libraries = str(args.psql.resolve().parent.parent / "lib")
        environment["LD_LIBRARY_PATH"] = os.pathsep.join(filter(None, [libraries, environment.get("LD_LIBRARY_PATH")]))
        result = subprocess.run([str(args.psql), "-X", "-v", "ON_ERROR_STOP=1", "-At"], input=sql.encode(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=environment)
        if result.returncode:
            raise RuntimeError("identity database provisioning failed; no credentials are printed")
        return result.stdout.decode().strip()
    return run("docker", "exec", "-i", args.postgres_container, "psql", "-X", "-v", "ON_ERROR_STOP=1", "-U", args.postgres_admin_user, "-d", "postgres", "-At", input=sql.encode())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", required=True, type=Path)
    runtime = parser.add_mutually_exclusive_group(required=True)
    runtime.add_argument("--postgres-container")
    runtime.add_argument("--native-binary", type=Path, help="Pinned verified native Zitadel executable; never downloads binaries")
    parser.add_argument("--postgres-admin-user", default="postgres")
    parser.add_argument("--psql", type=Path, default=Path("psql"))
    parser.add_argument("--postgres-admin-service-file", type=Path, help="Private libpq service file with [studio_identity_admin] connection")
    parser.add_argument("--postgres-host", default="127.0.0.1")
    parser.add_argument("--postgres-port", default=5432, type=int)
    parser.add_argument("--issuer", help="Public issuer origin; HTTPS outside loopback")
    parser.add_argument("--issuer-ca-file", type=Path, help="Private local file containing the installation issuer CA")
    parser.add_argument("--identity-mode", choices=("local", "hosted"), default="local")
    parser.add_argument("--foreground", action="store_true", help="Remain under the native lifecycle owner and forward termination to the owned provider")
    parser.add_argument("--apply", action="store_true", help="Execute the reviewed credential/access action manifest")
    parser.add_argument("--network", help="Existing Docker network shared with PostgreSQL; auto-detected when unambiguous")
    parser.add_argument("--studio-origin", default="http://localhost:8765")
    parser.add_argument("--port", default=17881, type=int)
    parser.add_argument("--name", default="studio-identity")
    parser.add_argument("--database", default="studio_identity")
    parser.add_argument("--role", default="studio_identity")
    args = parser.parse_args()
    unresolved = args.state_dir.expanduser().absolute()
    if any(path.is_symlink() for path in (unresolved, *unresolved.parents) if path not in (Path("/tmp"), Path("/var"))):
        parser.error("identity state cannot traverse symlinks")
    state = unresolved.resolve()
    checkout = next((parent for parent in Path(__file__).resolve().parents if (parent / "Cargo.toml").is_file() and (parent / "apps/studio").is_dir()), None)
    if checkout is not None and (state == checkout or checkout in state.parents):
        parser.error("--state-dir must be outside the repository")
    if not IDENTIFIER.fullmatch(args.database) or not IDENTIFIER.fullmatch(args.role):
        parser.error("database and role must be simple lowercase PostgreSQL identifiers")
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,62}", args.name):
        parser.error("invalid container name")
    origin = canonical_origin(args.studio_origin)
    issuer = args.issuer or f"http://localhost:{args.port}"
    issuer_origin = canonical_origin(issuer)
    global API_URL, PUBLIC_ISSUER
    API_URL = f"http://127.0.0.1:{args.port}"
    PUBLIC_ISSUER = issuer
    if not 1024 <= args.port <= 65535 or not 1 <= args.postgres_port <= 65535:
        parser.error("invalid identity or PostgreSQL port")
    if args.postgres_host not in ("localhost", "127.0.0.1", "::1"):
        parser.error("this native bootstrap connects only to installation-owned loopback PostgreSQL")
    if args.native_binary and not args.postgres_admin_service_file:
        parser.error("native provisioning requires --postgres-admin-service-file")
    if not args.apply:
        print(json.dumps(action_manifest(args), indent=2))
        return
    for ancestor in (state, *state.parents):
        if ancestor.is_symlink():
            parser.error("identity state cannot traverse symlinks")
    if not state.exists():
        with socket.socket() as listener:
            try:
                listener.bind(("127.0.0.1", args.port))
            except OSError:
                parser.error("identity port is occupied; choose a free port before provisioning")
    if state.exists() and (not state.is_dir() or state.stat().st_mode & 0o077 or state.stat().st_uid != os.geteuid()):
        parser.error("existing identity directory must be private and owned by this user")
    state.mkdir(parents=True, exist_ok=True)
    state.chmod(0o700)
    lock_path = state / ".provision.lock"
    if lock_path.exists() or lock_path.is_symlink():
        private_file(lock_path)
    lock = os.fdopen(os.open(lock_path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600), "a+")
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    settings_file = state / "runtime.json"
    fields = ("postgres_container", "studio_origin", "port", "name", "database", "role", "postgres_host", "postgres_port", "identity_mode", "issuer")
    if settings_file.exists():
        private_file(settings_file)
        saved = json.loads(settings_file.read_text())
        for field in fields:
            if saved.get(field, getattr(args, field)) != getattr(args, field):
                parser.error(f"{field} differs from the persisted installation; use a new state directory")
    else:
        saved = {field: getattr(args, field) for field in fields}
        saved.update(password=secrets.token_hex(24), masterkey=secrets.token_hex(16))
        private_write(settings_file, json.dumps(saved, indent=2))
    network = None
    if not args.native_binary:
        networks = json.loads(run("docker", "inspect", args.postgres_container))[0]["NetworkSettings"]["Networks"]
        network = args.network or (next(iter(networks)) if len(networks) == 1 else None)
        if not network or network not in networks or network == "bridge":
            parser.error("select an existing user-defined PostgreSQL Docker network with --network")
    marker = "studio-identity:" + hashlib.sha256(str(state).encode()).hexdigest()
    exists = postgres(args, f"SELECT count(*) FROM pg_roles WHERE rolname='{args.role}';")
    if exists == "0":
        postgres(args, f"BEGIN; CREATE ROLE {args.role} LOGIN PASSWORD '{saved['password']}'; COMMENT ON ROLE {args.role} IS '{marker}'; COMMIT;")
    else:
        owner = postgres(args, f"SELECT shobj_description(oid,'pg_authid') FROM pg_roles WHERE rolname='{args.role}';")
        if owner != marker:
            raise RuntimeError("database role already exists and is not owned by this identity installation; choose another --role")
    exists = postgres(args, f"SELECT count(*) FROM pg_database WHERE datname='{args.database}';")
    if exists == "0":
        postgres(args, f"CREATE DATABASE {args.database} OWNER {args.role};")
    else:
        owner = postgres(args, f"SELECT pg_get_userbyid(datdba) FROM pg_database WHERE datname='{args.database}';")
        if owner != args.role:
            raise RuntimeError("identity database is owned by a different PostgreSQL role")
    environment = {
        "ZITADEL_MASTERKEY": saved["masterkey"],
        "ZITADEL_EXTERNALDOMAIN": issuer_origin.hostname, "ZITADEL_EXTERNALPORT": str(issuer_origin.port or 443),
        "ZITADEL_EXTERNALSECURE": str(issuer_origin.scheme == "https").lower(), "ZITADEL_TLS_ENABLED": "false",
        "ZITADEL_PORT": str(args.port if args.native_binary else 8080),
        "ZITADEL_DATABASE_POSTGRES_DSN": f"postgresql://{args.role}:{saved['password']}@{args.postgres_host if args.native_binary else args.postgres_container}:{args.postgres_port if args.native_binary else 5432}/{args.database}?sslmode=disable",
        "ZITADEL_FIRSTINSTANCE_ORG_NAME": "Studio",
        "ZITADEL_SYSTEMDEFAULTS_PASSWORDHASHER_VERIFIERS": "argon2",
        "ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_USERNAME": "studio-identity-api",
        "ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_NAME": "Studio identity API",
        "ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINEKEY_TYPE": "1",
        "ZITADEL_FIRSTINSTANCE_MACHINEKEYPATH": str(state / "service-key.json") if args.native_binary else "/bootstrap/service-key.json",
        "ZITADEL_DEFAULTINSTANCE_FEATURES_LOGINV2_REQUIRED": "true",
        "ZITADEL_DEFAULTINSTANCE_FEATURES_LOGINV2_BASEURI": args.studio_origin.rstrip("/"),
        "ZITADEL_OIDC_DEFAULTLOGINURLV2": args.studio_origin.rstrip("/") + "/?authRequest=",
        "ZITADEL_OIDC_DEFAULTLOGOUTURLV2": args.studio_origin.rstrip("/") + "/?post_logout_redirect=",
    }
    env_file = state / "identity.env"
    private_write(env_file, "".join(f"{key}={value}\n" for key, value in environment.items()))
    if args.native_binary:
        owned = native_start(args, state, environment, (state / "installation.json").exists())
    else:
        containers = json.loads(run("docker", "ps", "-a", "--filter", "name=^/" + args.name + "$", "--format", "json") or "null")
        if containers:
            inspect = json.loads(run("docker", "inspect", args.name))[0]
            if inspect["Config"].get("Labels", {}).get("studio.identity.state") != str(state):
                raise RuntimeError("container name is already owned by another installation")
            if inspect["Config"]["Image"] != image():
                raise ValueError("identity image changed; back up the dedicated database and use the release upgrade workflow")
            run("docker", "start", args.name)
        else:
            # This is the only application process added. PostgreSQL is reused.
            run("docker", "run", "-d", "--name", args.name, "--label", "studio.identity.state=" + str(state),
                "--network", network, "--user", f"{os.getuid()}:{os.getgid()}", "--env-file", str(env_file),
                "--mount", f"type=bind,src={state},dst=/bootstrap", "-p", f"127.0.0.1:{args.port}:8080",
                image(), "start-from-init", "--masterkeyFromEnv", "--tlsMode", "external" if environment["ZITADEL_EXTERNALSECURE"] == "true" else "disabled")
    deadline = time.monotonic() + 90
    while True:
        try:
            json_request(issuer, "/debug/ready")
            break
        except (RuntimeError, OSError, urllib.error.URLError, json.JSONDecodeError):
            if time.monotonic() >= deadline:
                raise RuntimeError(f"identity server did not become ready; see {state / 'identity.log'}" if args.native_binary else f"identity server did not become ready; run docker logs {args.name}") from None
            time.sleep(1)
    key_file = state / "service-key.json"
    if not (state / "installation.json").exists():
        metadata = key_file.lstat()
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1 or metadata.st_uid != os.geteuid():
            raise ValueError("generated identity service key has unexpected ownership")
        key_file.chmod(0o600)
    private_file(key_file)
    key = json.loads(key_file.read_text())
    token = service_token(issuer, key_file, state)
    json_request(issuer, f"/admin/v1/members/{key['userId']}", token, {"roles": ["IAM_OWNER", "IAM_LOGIN_CLIENT", "IAM_ADMIN_IMPERSONATOR"]}, "PUT")
    reconcile_password_policy(issuer, token)
    security = json_request(issuer, "/admin/v1/policies/security", token)["policy"]
    if not security.get("enableImpersonation", False):
        json_request(issuer, "/admin/v1/policies/security", token, {
            "enableIframeEmbedding": security.get("enableIframeEmbedding", False),
            "allowedOrigins": security.get("allowedOrigins", []),
            "enableImpersonation": True,
        }, "PUT")
    login = {"required": True, "baseUri": args.studio_origin.rstrip("/")}
    current_login = json_request(issuer, "/v2/features/instance", token).get("loginV2", {})
    if any(current_login.get(key) != value for key, value in login.items()):
        json_request(issuer, "/v2/features/instance", token, {"loginV2": login}, "PUT")
    policy = {"accessTokenLifetime": "300s", "idTokenLifetime": "300s", "refreshTokenIdleExpiration": "86400s", "refreshTokenExpiration": "2592000s"}
    current_policy = json_request(issuer, "/admin/v1/settings/oidc", token).get("settings", {})
    if any(current_policy.get(key) != value for key, value in policy.items()):
        try:
            json_request(issuer, "/admin/v1/settings/oidc", token, policy, "POST")
        except RuntimeError as error:
            if "HTTP 409" not in str(error):
                raise
            json_request(issuer, "/admin/v1/settings/oidc", token, policy, "PUT")
    org = json_request(issuer, "/management/v1/orgs/me", token)["org"]["id"]
    projects = json_request(issuer, "/management/v1/projects/_search", token, {"query": {"limit": 100}}).get("result", [])
    def project(name):
        known = next((p["id"] for p in projects if p["name"] == name), None)
        return known or json_request(issuer, "/management/v1/projects", token, {"name": name, "projectRoleAssertion": True})["id"]
    project_id = project("Studio")
    import authorization
    authorized_request = lambda path, data, method: json_request(issuer, path, token, data, method)
    authorization.signing_key(state, authorized_request, private_write, private_file)
    service_authorization = authorization.reconcile(
        state, issuer, org, project_id, authorized_request, private_write, private_file,
        args.issuer_ca_file.resolve() if args.issuer_ca_file else None,
        service_transport_origin(bool(args.native_binary), issuer_origin, args.port))
    apps = json_request(issuer, f"/management/v1/projects/{project_id}/apps/_search", token, {"query": {"limit": 100}}).get("result", [])
    app = next((a for a in apps if a["name"] == "Studio browser"), None)
    if app:
        current = app["oidcConfig"]
        if current.get("redirectUris") != [args.studio_origin + "/auth/callback"] or current.get("postLogoutRedirectUris") != [args.studio_origin]:
            raise ValueError("existing Studio OAuth callback configuration differs; review a separate client update")
        client_id = current["clientId"]
    else:
        app = json_request(issuer, f"/management/v1/projects/{project_id}/apps/oidc", token, {
            "name": "Studio browser", "redirectUris": [args.studio_origin.rstrip("/") + "/auth/callback"],
            "postLogoutRedirectUris": [args.studio_origin.rstrip("/")],
            "responseTypes": ["OIDC_RESPONSE_TYPE_CODE"], "grantTypes": ["OIDC_GRANT_TYPE_AUTHORIZATION_CODE"],
            "appType": "OIDC_APP_TYPE_USER_AGENT", "authMethodType": "OIDC_AUTH_METHOD_TYPE_NONE",
            "accessTokenType": "OIDC_TOKEN_TYPE_JWT", "version": "OIDC_VERSION_1_0", "loginVersion": {"loginV2": {"baseUri": args.studio_origin.rstrip("/")}},
            "devMode": origin.scheme == "http",
        })
        client_id = app["clientId"]
    setup_file = state / "setup-token"
    if not setup_file.exists() and not setup_file.is_symlink():
        private_write(setup_file, secrets.token_urlsafe(32))
    private_file(setup_file)
    backend = {
        "STUDIO_PUBLIC_ORIGIN": args.studio_origin.rstrip("/"), "STUDIO_ZITADEL_API_URL": API_URL,
        "STUDIO_OIDC_ISSUER": issuer, "STUDIO_ZITADEL_SERVICE_KEY_FILE": str(key_file),
        "STUDIO_OIDC_CLIENT_ID": client_id, "STUDIO_ZITADEL_ORG_ID": org, "STUDIO_ZITADEL_PROJECT_ID": project_id,
        "STUDIO_IDENTITY_ROLE_SYNC": "false", "STUDIO_IDENTITY_MODE": args.identity_mode, "STUDIO_IDENTITY_SETUP_TOKEN_FILE": str(setup_file),
    }
    backend.update(service_authorization)
    private_write(state / "backend.env", "".join(f"{key}={shlex.quote(value)}\n" for key, value in backend.items()))
    private_write(state / "backend.json", json.dumps(backend, indent=2))
    proof = {"issuer": issuer, "image": image() if not args.native_binary else None, "org_id": org, "project_id": project_id, "client_id": client_id, "node_runtime": False}
    private_write(state / "installation.json", json.dumps(proof, indent=2))
    print(json.dumps({"status": "ready", "issuer": issuer, "backend_env": str(state / "backend.env"), "setup_token_file": str(setup_file), "node_runtime": False}))
    if args.foreground:
        if not args.native_binary:
            raise ValueError("foreground mode requires the native runtime")
        record = owned
        def stop(signum, _frame):
            if process_identity(record["pid"]) == record["signature"]:
                os.kill(record["pid"], signum)
            raise SystemExit(0)
        signal.signal(signal.SIGTERM, stop)
        signal.signal(signal.SIGINT, stop)
        fcntl.flock(lock, fcntl.LOCK_UN)
        while process_identity(record["pid"]) == record["signature"]:
            time.sleep(.5)
        raise RuntimeError("owned native identity process stopped")



if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError, KeyError, urllib.error.URLError, http.client.HTTPException) as error:
        raise SystemExit(str(error)) from None
