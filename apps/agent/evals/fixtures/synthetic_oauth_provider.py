#!/usr/bin/env python3
"""Loopback-only synthetic OAuth/PKCE source. No real account or provider access."""
import argparse
import base64
import hashlib
import html
import json
import os
import secrets
import sqlite3
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def one(values, key):
    entries = values.get(key, [])
    if len(entries) != 1:
        raise ValueError("Missing or duplicate field")
    return entries[0]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass  # Authorization URLs, codes, and tokens never enter request logs.

    def send(self, status, value, content_type="application/json", location=None):
        body = json.dumps(value).encode() if content_type == "application/json" else value.encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        if location:
            self.send_header("Location", location)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        try:
            self.get()
        except (ValueError, KeyError):
            self.send(400, {"error": "invalid_request"})

    def get(self):
        route = urlsplit(self.path)
        origin, db = self.server.origin, self.server.db
        if route.path == "/.well-known/oauth-protected-resource/resource":
            return self.send(200, {"resource": origin + "/resource", "authorization_servers": [origin], "scopes_supported": ["read"]})
        if route.path == "/.well-known/oauth-authorization-server":
            return self.send(200, {"issuer": origin, "authorization_endpoint": origin + "/authorize", "token_endpoint": origin + "/token", "registration_endpoint": origin + "/register", "code_challenge_methods_supported": ["S256"], "response_types_supported": ["code"], "grant_types_supported": ["authorization_code"], "token_endpoint_auth_methods_supported": ["none"]})
        if route.path == "/_fixture/metrics":
            return self.send(200, {"synthetic": True, "tokenExchanges": db.execute("SELECT count(*) FROM codes WHERE used=1").fetchone()[0], "protectedReads": self.server.reads})
        if route.path == "/authorize":
            args = parse_qs(route.query)
            client, redirect = one(args, "client_id"), one(args, "redirect_uri")
            if redirect != self.server.callback or not db.execute("SELECT 1 FROM clients WHERE id=?", (client,)).fetchone():
                raise ValueError("Unregistered redirect")
            if one(args, "response_type") != "code" or one(args, "code_challenge_method") != "S256" or one(args, "resource") != origin + "/resource":
                raise ValueError("Invalid authorization")
            state, challenge = one(args, "state"), one(args, "code_challenge")
            if not 32 <= len(state) <= 256 or len(challenge) != 43:
                raise ValueError("Invalid PKCE")
            nonce = secrets.token_urlsafe(32)
            db.execute("INSERT INTO consents VALUES(?,?,?,?)", (digest(nonce), json.dumps(args), int(time.time()) + 300, 0))
            db.commit()
            return self.send(200, '<!doctype html><html lang="en"><title>Synthetic research fixture</title><h1>Connect synthetic research</h1><p>This fixture grants access only to synthetic qualification content.</p><form method="post" action="/authorize"><input type="hidden" name="nonce" value="' + html.escape(nonce) + '"><button name="decision" value="allow">Allow synthetic read</button><button name="decision" value="deny">Decline</button></form></html>', "text/html")
        if route.path == "/read":
            authorization = self.headers.get("Authorization", "")
            token = authorization.removeprefix("Bearer ")
            if not authorization.startswith("Bearer ") or not db.execute("SELECT 1 FROM tokens WHERE hash=? AND expires>?", (digest(token), int(time.time()))).fetchone():
                return self.send(401, {"error": "invalid_token"})
            self.server.reads += 1
            return self.send(200, "Synthetic research finding: reversible canary releases limit deployment risk. Qualification marker: synthetic-native-oauth.", "text/plain")
        return self.send(404, {"error": "not_found"})

    def do_POST(self):
        try:
            self.post()
        except (ValueError, KeyError, json.JSONDecodeError):
            self.send(400, {"error": "invalid_request"})

    def post(self):
        origin, db = self.server.origin, self.server.db
        length = int(self.headers.get("Content-Length", "0"))
        if not 0 < length <= 8192:
            raise ValueError("Body exceeds bound")
        body = self.rfile.read(length).decode()
        route = urlsplit(self.path).path
        if route == "/register":
            value = json.loads(body)
            if value.get("redirect_uris") != [self.server.callback] or value.get("token_endpoint_auth_method", "none") != "none":
                raise ValueError("Unexpected client redirect")
            client = "synthetic-" + secrets.token_urlsafe(20)
            db.execute("INSERT INTO clients VALUES(?)", (client,))
            db.commit()
            return self.send(201, {"client_id": client, "redirect_uris": [self.server.callback], "token_endpoint_auth_method": "none"})
        args = parse_qs(body)
        if route == "/authorize":
            nonce, decision = one(args, "nonce"), one(args, "decision")
            if decision not in ("allow", "deny"):
                raise ValueError("Invalid consent")
            consent = db.execute("SELECT payload,expires,used FROM consents WHERE hash=?", (digest(nonce),)).fetchone()
            if not consent or consent[1] <= time.time() or consent[2]:
                raise ValueError("Expired or reused consent")
            original = json.loads(consent[0])
            db.execute("UPDATE consents SET used=1 WHERE hash=?", (digest(nonce),))
            result = {"state": one(original, "state")}
            if decision == "allow":
                code = secrets.token_urlsafe(32)
                db.execute("INSERT INTO codes VALUES(?,?,?,?,?,0)", (digest(code), one(original, "client_id"), one(original, "redirect_uri"), one(original, "code_challenge"), int(time.time()) + 300))
                result["code"] = code
            else:
                result["error"] = "access_denied"
            db.commit()
            return self.send(303, "", "text/plain", self.server.callback + "?" + urlencode(result))
        if route == "/token":
            code = db.execute("SELECT client,redirect,challenge,expires,used FROM codes WHERE hash=?", (digest(one(args, "code")),)).fetchone()
            challenge = base64.urlsafe_b64encode(hashlib.sha256(one(args, "code_verifier").encode()).digest()).decode().rstrip("=")
            if not code or code[4] or code[3] <= time.time() or code[:3] != (one(args, "client_id"), one(args, "redirect_uri"), challenge) or one(args, "grant_type") != "authorization_code" or one(args, "resource") != origin + "/resource":
                return self.send(400, {"error": "invalid_grant"})
            token = secrets.token_urlsafe(32)
            db.execute("UPDATE codes SET used=1 WHERE hash=?", (digest(one(args, "code")),))
            db.execute("INSERT INTO tokens VALUES(?,?)", (digest(token), int(time.time()) + 3600))
            db.commit()
            return self.send(200, {"access_token": token, "token_type": "Bearer", "expires_in": 3600, "scope": "read"})
        return self.send(404, {"error": "not_found"})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--native-origin", default="http://127.0.0.1:17511")
    parser.add_argument("--state", required=True)
    options = parser.parse_args()
    native = urlsplit(options.native_origin)
    if native.scheme != "http" or native.hostname not in ("localhost", "127.0.0.1", "::1") or native.path not in ("", "/") or native.query or native.fragment or native.username:
        parser.error("Synthetic fixture requires an exact loopback native origin")
    os.umask(0o077)
    db = sqlite3.connect(options.state)
    db.executescript("CREATE TABLE IF NOT EXISTS clients(id TEXT PRIMARY KEY);CREATE TABLE IF NOT EXISTS consents(hash TEXT PRIMARY KEY,payload TEXT,expires INTEGER,used INTEGER);CREATE TABLE IF NOT EXISTS codes(hash TEXT PRIMARY KEY,client TEXT,redirect TEXT,challenge TEXT,expires INTEGER,used INTEGER);CREATE TABLE IF NOT EXISTS tokens(hash TEXT PRIMARY KEY,expires INTEGER);")
    server = HTTPServer(("127.0.0.1", options.port), Handler)
    server.origin = "http://127.0.0.1:" + str(server.server_port)
    server.callback = options.native_origin.rstrip("/") + "/eve/v1/oauth/callback"
    server.db, server.reads = db, 0
    print(json.dumps({"origin": server.origin, "synthetic": True}), flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
