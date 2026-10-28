#!/usr/bin/env python3
"""Real PostgreSQL + signed local OIDC + HTTP session exchange qualification.

Run: python3 tests/federation_e2e.py --binary /absolute/path/to/foundry
Requires PostgreSQL tools and Python cryptography. Owns and removes all fixtures.
"""
import argparse
import base64
import hashlib
import http.cookiejar
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography import x509
import ipaddress


def b64(value):
    return base64.urlsafe_b64encode(value).rstrip(b"=").decode()


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None


class Browser:
    def __init__(self):
        self.cookies = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.cookies), NoRedirect())

    def request(self, url, payload=None, token=None, extra_headers=None, method=None):
        headers = {"Accept": "application/json"}
        data = None
        if payload is not None:
            data = json.dumps(payload).encode()
            headers["Content-Type"] = "application/json"
        if token:
            headers["Authorization"] = "Bearer " + token
        headers.update(extra_headers or {})
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            response = self.opener.open(request, timeout=15)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            return response.status, response.headers, response.read()

    def walk(self, url):
        for _ in range(12):
            status, headers, body = self.request(url)
            if status not in (302, 303):
                return status, headers, body
            url = urllib.parse.urljoin(url, headers["Location"])
        raise AssertionError("redirect loop")


class Issuer(BaseHTTPRequestHandler):
    key = Ed25519PrivateKey.generate()
    subject = "owner-a"
    fault = None
    codes = {}

    def log_message(self, *_):
        pass

    def answer(self, body, status=200, location=None):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        if location:
            self.send_header("Location", location)
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path == "/.well-known/openid-configuration":
            return self.answer({"issuer": self.server.origin,
                                "authorization_endpoint": self.server.origin + "/authorize",
                                "token_endpoint": self.server.origin + "/token",
                                "jwks_uri": self.server.origin + "/jwks"})
        if parsed.path == "/jwks":
            public = self.key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
            jwk = {"kty": "OKP", "crv": "Ed25519", "kid": "test-1", "alg": "EdDSA", "use": "sig", "x": b64(public)}
            if self.fault == "key_use": jwk['use'] = 'enc'
            if self.fault == "key_ops": jwk['key_ops'] = ['encrypt']
            if self.fault == "key_alg": jwk['alg'] = 'RS256'
            return self.answer({"keys": [jwk, jwk] if self.fault == "duplicate_kid" else [jwk]})
        if parsed.path == "/authorize":
            params = dict(urllib.parse.parse_qsl(parsed.query))
            assert params["code_challenge_method"] == "S256"
            assert params["client_id"] == "test-client"
            code = secrets.token_urlsafe(32)
            self.codes[code] = {**params, "subject": self.subject, "fault": self.fault}
            return self.answer({}, 302, params["redirect_uri"] + "?" + urllib.parse.urlencode({"code": code, "state": params["state"]}))
        self.answer({}, 404)

    def do_POST(self):
        params = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["Content-Length"])).decode()))
        context = self.codes.pop(params.get("code"), None)
        if not context or params.get("client_secret") != "fixture-client-secret":
            return self.answer({}, 400)
        if b64(hashlib.sha256(params.get("code_verifier", "").encode()).digest()) != context["code_challenge"]:
            return self.answer({}, 400)
        assert params["redirect_uri"] == context["redirect_uri"]
        claims = {"iss": self.server.origin, "aud": "test-client", "sub": context["subject"],
                  "nonce": context["nonce"], "iat": int(time.time()), "exp": int(time.time()) + 1800,
                  "email": "same@example.test", "email_verified": True, "name": "Test owner"}
        fault = context["fault"]
        if fault == "nonce": claims["nonce"] = "wrong"
        if fault == "audience": claims["aud"] = "wrong"
        if fault == "issuer": claims["iss"] = "https://wrong.example.test"
        if fault == "expired": claims["exp"] = int(time.time()) - 5
        message = b64(json.dumps({"alg": "EdDSA", "kid": "test-1"}).encode()) + "." + b64(json.dumps(claims).encode())
        key = Ed25519PrivateKey.generate() if fault == "signature" else self.key
        token = message + "." + b64(key.sign(message.encode()))
        return self.answer({"id_token": token, "token_type": "Bearer"})


class PrivateProxy(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        if not self.path.startswith('/internal/federation/'):
            self.send_error(404)
            return
        data = self.rfile.read(int(self.headers['Content-Length']))
        request = urllib.request.Request(self.server.upstream + self.path, data=data,
                                         headers={'Content-Type': 'application/json',
                                                  'Authorization': self.headers.get('Authorization', '')})
        try:
            response = urllib.request.urlopen(request, timeout=10)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            body = response.read()
            self.send_response(response.status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)


def private_tls(root, upstream):
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(x509.oid.NameOID.COMMON_NAME, 'Federation fixture')])
    certificate = (x509.CertificateBuilder().subject_name(name).issuer_name(name)
                   .public_key(key.public_key()).serial_number(x509.random_serial_number())
                   .not_valid_before(datetime.now(timezone.utc) - timedelta(minutes=1))
                   .not_valid_after(datetime.now(timezone.utc) + timedelta(days=1))
                   .add_extension(x509.BasicConstraints(ca=True, path_length=None), True)
                   .sign(key, hashes.SHA256()))
    leaf = (x509.CertificateBuilder()
            .subject_name(x509.Name([x509.NameAttribute(x509.oid.NameOID.COMMON_NAME, 'private-api')]))
            .issuer_name(name).public_key(key.public_key()).serial_number(x509.random_serial_number())
            .not_valid_before(datetime.now(timezone.utc) - timedelta(minutes=1))
            .not_valid_after(datetime.now(timezone.utc) + timedelta(days=1))
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), True)
            .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address('127.0.0.1'))]), False)
            .sign(key, hashes.SHA256()))
    cafile, certfile, keyfile = root / 'private-ca.pem', root / 'private-tls.pem', root / 'private-tls.key'
    cafile.write_bytes(certificate.public_bytes(Encoding.PEM))
    certfile.write_bytes(leaf.public_bytes(Encoding.PEM))
    keyfile.write_bytes(key.private_bytes(Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    keyfile.chmod(0o600)
    server = ThreadingHTTPServer(('127.0.0.1', port()), PrivateProxy)
    server.upstream = upstream
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(certfile, keyfile)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, cafile


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--web-dir", type=Path)
    parser.add_argument("--browser-script", type=Path)
    args = parser.parse_args()
    processes = []
    with tempfile.TemporaryDirectory(prefix="foundry-federation-") as temporary:
        root = Path(temporary)
        pgport = port()
        pgdata = root / "postgres"
        def run(command):
            subprocess.run(command, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        run(["initdb", "-D", str(pgdata), "-A", "trust", "--no-locale"])
        run(["pg_ctl", "-D", str(pgdata), "-l", str(root / "postgres.log"), "-o", f"-p {pgport} -h 127.0.0.1 -k {root}", "-w", "start"])
        issuer = ThreadingHTTPServer(("127.0.0.1", port()), Issuer)
        issuer.origin = f"http://127.0.0.1:{issuer.server_port}"
        private = None
        threading.Thread(target=issuer.serve_forever, daemon=True).start()
        try:
            dbuser = os.environ.get("USER", "postgres")
            def sql(db, statement):
                return subprocess.check_output(["psql", "-h", "127.0.0.1", "-p", str(pgport), "-U", dbuser,
                                                "-d", db, "-At", "-v", "ON_ERROR_STOP=1", "-c", statement], stderr=subprocess.PIPE).decode().strip()
            for database in ("dashboard", "tenant_a", "tenant_b"):
                sql("postgres", f"CREATE DATABASE {database}")
            dashboard = f"http://127.0.0.1:{port()}"
            platform_token = secrets.token_urlsafe(32)
            tenant_token = {name: secrets.token_urlsafe(32) for name in ("a", "b")}
            tenant_origin = {name: f"http://127.0.0.1:{port()}" for name in ("a", "b")}
            orgs = {name: str(uuid.uuid4()) for name in ("a", "b")}
            base_env = {key: value for key, value in os.environ.items() if not key.startswith("FOUNDRY_")}
            def launch(database, origin, settings):
                env = {**base_env, "DATABASE_URL": f"postgres://{dbuser}@127.0.0.1:{pgport}/{database}",
                       "FOUNDRY_BIND": "127.0.0.1:" + urllib.parse.urlparse(origin).netloc.split(":")[1],
                       "FOUNDRY_PUBLIC_ORIGIN": origin, "FOUNDRY_WEB_DIR": str(args.web_dir.resolve() if args.web_dir else root),
                       "FOUNDRY_FEDERATION_LOOPBACK_TEST": "true", **settings}
                logfile = (root / f"{database}.log").open("wb")
                process = subprocess.Popen([str(args.binary.resolve())], env=env, stdout=logfile, stderr=logfile)
                logfile.close()
                processes.append(process)
                for _ in range(100):
                    if process.poll() is not None:
                        raise AssertionError(f"{database} exited: " + (root / f"{database}.log").read_text()[-3000:])
                    try:
                        if Browser().request(origin + "/healthz")[0] == 204:
                            return
                    except OSError:
                        pass
                    time.sleep(0.1)
                raise AssertionError("server startup timeout")
            launch("dashboard", dashboard, {"FOUNDRY_FEDERATION_MODE": "dashboard",
                   "FOUNDRY_FEDERATION_PLATFORM_TOKEN": platform_token, "TEST_OIDC_SECRET": "fixture-client-secret",
                   "FOUNDRY_OIDC_PROVIDERS_JSON": json.dumps([{"id": "test", "name": "Test", "issuer": issuer.origin,
                                                              "client_id": "test-client", "client_secret_env": "TEST_OIDC_SECRET"}])})
            private, certfile = private_tls(root, dashboard)
            admin = Browser()
            for name in ("a", "b"):
                result = admin.request(dashboard + "/internal/federation/tenants", {
                    "tenant_id": "tenant-" + name, "organization_id": orgs[name], "origin": tenant_origin[name],
                    "service_token": tenant_token[name], "bootstrap_provider": "test",
                    "bootstrap_issuer": issuer.origin, "bootstrap_subject": "owner-a"}, platform_token)
                assert result[0] == 200, result[2]
                launch("tenant_" + name, tenant_origin[name], {"FOUNDRY_FEDERATION_MODE": "tenant",
                    "FOUNDRY_FEDERATION_DASHBOARD_ORIGIN": dashboard, "FOUNDRY_FEDERATION_TENANT_ID": "tenant-" + name,
                    "FOUNDRY_FEDERATION_DASHBOARD_API_ORIGIN": f"https://127.0.0.1:{private.server_port}",
                    "FOUNDRY_FEDERATION_CA_FILE": str(certfile),
                    "FOUNDRY_FEDERATION_TENANT_TOKEN": tenant_token[name], "FOUNDRY_FEDERATION_ORGANIZATION_ID": orgs[name]})
            browser = Browser()
            # Stop before consume to test browser binding and code replay.
            status, headers, body = browser.request(tenant_origin["a"] + "/auth/login")
            assert status == 303, (status, body)
            url = headers["Location"]
            for _ in range(10):
                status, headers, body = browser.request(url)
                assert status in (302, 303), body
                url = urllib.parse.urljoin(url, headers["Location"])
                if url.startswith(tenant_origin["a"] + "/auth/consume"):
                    break
            else:
                raise AssertionError("missing tenant redirect")
            assert Browser().request(url)[0] == 401, "foreign browser consumed bound code"
            wrong = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(url).query))
            wrong["binding_hash"] = "0" * 64
            assert admin.request(dashboard + "/internal/federation/exchange", wrong, tenant_token["b"])[0] == 401
            assert browser.request(url)[0] == 303
            assert browser.request(url)[0] == 401, "code replay accepted"
            status, _, body = browser.request(tenant_origin["a"] + "/auth/session")
            assert status == 200, body
            session = json.loads(body)
            user_id = session["user"]["id"]
            assert session["organizations"][0]["id"] == orgs["a"]
            cookies = [cookie for cookie in browser.cookies if "session" in cookie.name]
            assert all(not cookie.domain_specified for cookie in cookies), "session cookie has a Domain attribute"
            assert browser.walk(tenant_origin["b"] + "/auth/login")[0] in (200, 404)
            assert browser.request(tenant_origin["b"] + "/auth/session")[0] == 200
            # Actual signed token validation failures, not mocked verifier calls.
            for fault in ("nonce", "audience", "issuer", "expired", "signature", "key_use", "key_ops", "key_alg", "duplicate_kid"):
                Issuer.fault = fault
                assert Browser().walk(dashboard + "/auth/login")[0] == 401, fault
            Issuer.fault = None
            Issuer.subject = "uninvited-same-email"
            assert Browser().walk(dashboard + "/auth/login")[0] == 403, "email matched another identity"
            assert sql("dashboard", "SELECT count(*) FROM users") == "1"
            assert admin.request(dashboard + "/internal/federation/tenants", {
                "tenant_id": "tenant-b", "organization_id": orgs["b"], "origin": tenant_origin["b"],
                "service_token": tenant_token["b"], "bootstrap_provider": "test",
                "bootstrap_issuer": issuer.origin, "bootstrap_subject": "uninvited-same-email"}, platform_token)[0] == 200
            other = Browser()
            other.walk(dashboard + "/auth/login")
            other_id = json.loads(other.request(dashboard + "/auth/session")[2])["user"]["id"]
            assert other_id != user_id and sql("dashboard", "SELECT count(*) FROM users") == "2", "invited identities merged by email"
            Issuer.subject = "owner-a"
            if args.browser_script:
                subprocess.run(["node", str(args.browser_script.resolve()), dashboard, tenant_origin["a"]], check=True)
            # Expired handoffs fail even with the correct browser nonce.
            expired_browser = Browser()
            status, headers, _ = expired_browser.request(tenant_origin["a"] + "/auth/login")
            request_id = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(headers["Location"]).query))["request"]
            sql("dashboard", f"UPDATE federation_handoffs SET expires_at=now()-interval '1 second' WHERE id='{request_id}'")
            assert expired_browser.request(headers["Location"])[0] == 401
            # Revoking one tenant does not revoke the same person's other tenant.
            sql("dashboard", f"UPDATE memberships SET active=false WHERE org_id='{orgs['a']}' AND user_id='{user_id}'")
            assert browser.request(tenant_origin["a"] + "/auth/session")[0] == 401
            assert browser.request(tenant_origin["b"] + "/auth/session")[0] == 200
            sql("dashboard", f"UPDATE memberships SET active=true WHERE org_id='{orgs['a']}' AND user_id='{user_id}'")
            sql("dashboard", f"UPDATE federation_invitations SET revoked_at=now() WHERE org_id='{orgs['a']}'")
            assert browser.request(tenant_origin["a"] + "/auth/session")[0] == 401
            assert browser.request(tenant_origin["b"] + "/auth/session")[0] == 200
            central = json.loads(browser.request(dashboard + "/auth/session")[2])
            assert browser.request(dashboard + "/auth/logout", {}, extra_headers={
                "Origin": dashboard, "X-Foundry-CSRF": central["csrfToken"]})[0] == 200
            assert browser.request(tenant_origin["b"] + "/auth/session")[0] == 401, "central logout left tenant session usable"
            assert admin.request(dashboard + '/internal/federation/tenants/tenant-b', token=platform_token, method='DELETE')[0] == 204
            assert admin.request(dashboard + '/internal/federation/tenants/tenant-b', token=platform_token, method='DELETE')[0] == 204
            assert Browser().request(tenant_origin['b'] + '/auth/login')[0] == 401, 'deleted tenant retained federation access'
            if args.browser_script:
                subprocess.run(["node", str(args.browser_script.resolve()), dashboard, tenant_origin["a"], '--empty'], check=True)
            assert Browser().request(dashboard + "/internal/federation/tenants", {
                "tenant_id": "unauthorized", "organization_id": str(uuid.uuid4()),
                "origin": "https://unauthorized.example", "service_token": "x" * 40}, "x" * 40)[0] == 401
            print("PASS: real OIDC/PKCE, signed-token rejection, two-tenant sessions, browser binding, replay/expiry, and revocation")
        finally:
            for process in processes:
                process.terminate()
            for process in processes:
                try: process.wait(timeout=10)
                except subprocess.TimeoutExpired: process.kill(); process.wait()
            issuer.shutdown()
            if private:
                private.shutdown()
            run(["pg_ctl", "-D", str(pgdata), "-m", "immediate", "-w", "stop"])


if __name__ == "__main__":
    main()
