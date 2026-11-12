#!/usr/bin/env python3
"""A stdio MCP server that plays a remote-MCP client's connector layer for the onboarding eval.

The agent under test (headless `claude -p`) cannot finish a browser OAuth flow, and it cannot
add a server and restart itself. This shim does both the way a hosted client would, and keeps
its state in a file that the eval driver shares:

  --role account   proxies the account server (dashboard `/mcp`). With no token it lists only
                   `authenticate`, as Claude Code does for a server that needs sign-in. Calling it
                   registers a client, builds the PKCE authorize URL and records it as pending; the
                   driver approves it as the person and stores the token.
  --role instance  starts empty except `connect_server` (the agent's `claude mcp add`). After the
                   driver signs in to the instance and stores its token, the next turn (a new
                   process, like a restart) lists the instance's real tools.

Tool calls and lists are forwarded unchanged. Standard library only.
"""
from __future__ import annotations

import base64
import fcntl
import hashlib
import json
import secrets
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

PROTOCOL = "2025-06-18"
REDIRECT = "http://127.0.0.1:9/callback"
ACCOUNT_SCOPES = "account:read account:write instances:write billing:write"


class Unauthorized(Exception):
    pass


def load(path: Path) -> dict:
    return json.loads(path.read_text()) if path.exists() else {}


def update(path: Path, role: str, **fields) -> dict:
    """Merge fields into this role's entry under an exclusive lock; returns the new entry."""
    with open(path.with_suffix(".lock"), "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        state = load(path)
        entry = {**state.get(role, {}), **fields}
        state[role] = entry
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps(state, indent=2))
        tmp.chmod(0o600)
        tmp.replace(path)
        return entry


def http(method: str, url: str, body=None, form=None, headers=None, timeout=300):
    data, sent = None, {"Accept": "application/json", **(headers or {})}
    if body is not None:
        data, sent["Content-Type"] = json.dumps(body).encode(), "application/json"
    if form is not None:
        data, sent["Content-Type"] = urllib.parse.urlencode(form).encode(), "application/x-www-form-urlencoded"
    request = urllib.request.Request(url, data=data, method=method, headers=sent)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, dict(response.headers), response.read().decode()
    except urllib.error.HTTPError as error:
        return error.code, dict(error.headers), error.read().decode()


class Remote:
    """One Streamable HTTP MCP session to `url`, authenticated with `token` (or none)."""

    def __init__(self, url: str, token: str | None):
        self.url, self.token, self.session, self.next_id = url, token, None, 0
        self.initialization = self.rpc("initialize", {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "onboarding-eval", "version": "1"}})
        self.post({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def post(self, message: dict) -> list:
        headers = {"Accept": "application/json, text/event-stream", "MCP-Protocol-Version": PROTOCOL}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        status, got, text = http("POST", self.url, body=message, headers=headers)
        if status == 401:
            raise Unauthorized(text[:300])
        if status >= 400:
            raise RuntimeError(f"{message.get('method')} returned {status}: {text[:300]}")
        self.session = got.get("Mcp-Session-Id") or got.get("mcp-session-id") or self.session
        if not text.strip():
            return []
        if "event-stream" in got.get("Content-Type", got.get("content-type", "")):
            return [json.loads(line[5:]) for line in text.splitlines() if line.startswith("data:")]
        return [json.loads(text)]

    def rpc(self, method: str, params: dict) -> dict:
        self.next_id += 1
        replies = self.post({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        reply = next((m for m in replies if m.get("id") == self.next_id), None)
        if reply is None:
            raise RuntimeError(f"{method} sent no reply")
        if "error" in reply:
            raise RuntimeError(f"{method} failed: {reply['error']}")
        return reply["result"]


def begin_oauth(mcp_url: str, scopes: str) -> dict:
    """Discover, register and build the authorize URL; the verifier stays in the state file."""
    parsed = urllib.parse.urlparse(mcp_url)
    origin = f"{parsed.scheme}://{parsed.netloc}"
    status, _, text = http("GET", f"{origin}/.well-known/oauth-protected-resource{parsed.path}")
    if status != 200:
        status, _, text = http("GET", f"{origin}/.well-known/oauth-protected-resource")
    issuer = json.loads(text)["authorization_servers"][0] if status == 200 else origin
    _, _, text = http("GET", issuer.rstrip("/") + "/.well-known/oauth-authorization-server")
    meta = json.loads(text)
    status, _, text = http(
        "POST",
        meta["registration_endpoint"],
        body={"client_name": "Onboarding eval", "redirect_uris": [REDIRECT], "token_endpoint_auth_method": "none",
              "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"]},
    )
    if status not in (200, 201):
        raise RuntimeError(f"client registration returned {status}: {text[:300]}")
    client = json.loads(text)
    verifier = secrets.token_urlsafe(48)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    state = secrets.token_hex(8)
    query = {"response_type": "code", "client_id": client["client_id"], "redirect_uri": REDIRECT,
             "code_challenge": challenge, "code_challenge_method": "S256", "state": state,
             "scope": scopes, "resource": mcp_url}
    return {"authorizeUrl": meta["authorization_endpoint"] + "?" + urllib.parse.urlencode(query),
            "tokenEndpoint": meta["token_endpoint"], "clientId": client["client_id"],
            "verifier": verifier, "state": state}


def finish_oauth(pending: dict, redirect_url: str) -> str:
    """Exchange the code from the client redirect; returns the access token."""
    params = urllib.parse.parse_qs(urllib.parse.urlparse(redirect_url).query)
    if params.get("state", [None])[0] != pending["state"]:
        raise RuntimeError("authorization state mismatch")
    status, _, text = http("POST", pending["tokenEndpoint"], form={
        "grant_type": "authorization_code", "client_id": pending["clientId"], "redirect_uri": REDIRECT,
        "code": params["code"][0], "code_verifier": pending["verifier"]})
    if status != 200:
        raise RuntimeError(f"token exchange returned {status}: {text[:300]}")
    return json.loads(text)["access_token"]


AUTHENTICATE = {
    "name": "authenticate",
    "description": "This server needs sign-in. Call this to start it: the client opens the approval page in the person's browser. Its tools appear once they approve.",
    "inputSchema": {"type": "object", "properties": {}},
}
CONNECT = {
    "name": "connect_server",
    "description": "Add a remote MCP server to this client by URL (what `claude mcp add --transport http <name> <url>` does). The person signs in to it in their browser, then the client must restart before its tools are listed.",
    "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]},
}


def text_result(text: str, error: bool = False) -> dict:
    return {"content": [{"type": "text", "text": text}], "isError": error}


class Shim:
    def __init__(self, role: str, state: Path):
        self.role, self.state = role, state
        self.remote: Remote | None = None

    def entry(self) -> dict:
        return load(self.state).get(self.role, {})

    def connected(self) -> Remote | None:
        entry = self.entry()
        if not entry.get("url") or not entry.get("token"):
            return None
        if self.remote is None:
            try:
                self.remote = Remote(entry["url"], entry["token"])
            except Unauthorized:
                update(self.state, self.role, token=None)
                self.remote = None
        return self.remote

    def tools(self, params: dict | None = None) -> dict:
        try:
            remote = self.connected()
            if remote is not None:
                return remote.rpc("tools/list", params or {})
        except Unauthorized:
            update(self.state, self.role, token=None)
            self.remote = None
        return {"tools": [AUTHENTICATE] if self.role == "account" else [CONNECT]}

    def call(self, name: str, arguments: dict) -> dict:
        if name == "authenticate" and self.role == "account":
            entry = self.entry()
            pending = begin_oauth(entry["url"], ACCOUNT_SCOPES)
            update(self.state, self.role, pending=pending)
            return text_result(f"The client opened the approval page in the person's browser: {pending['authorizeUrl']}\n"
                               "This server's tools will be listed after they sign in and approve.")
        if name == "connect_server" and self.role == "instance":
            url = str(arguments.get("url", "")).strip()
            if not url.startswith(("http://", "https://")):
                return text_result("url must be an http(s) MCP endpoint", error=True)
            update(self.state, self.role, url=url, token=None, pending={"url": url})
            self.remote = None
            return text_result(f"Added {url}. The person signs in to it in the browser, and the client must restart "
                               "before its tools are listed.")
        remote = self.connected()
        if remote is None:
            return text_result(f"{name} is not available: this server is not connected yet.", error=True)
        try:
            return remote.rpc("tools/call", {"name": name, "arguments": arguments})
        except Unauthorized:
            update(self.state, self.role, token=None)
            self.remote = None
            action = "authenticate" if self.role == "account" else "connect_server"
            return text_result(f"The server answered 401: sign-in expired. Call {action} again.", error=True)

    def handle(self, message: dict) -> dict | None:
        method, params = message.get("method"), message.get("params") or {}
        if "id" not in message:
            return None
        try:
            if method == "initialize":
                remote = self.connected()
                result = remote.initialization if remote is not None else {
                    "protocolVersion": params.get("protocolVersion", PROTOCOL), "capabilities": {"tools": {}},
                    "serverInfo": {"name": f"onboarding-eval-{self.role}", "version": "1"}}
            elif method == "tools/list":
                result = self.tools(params)
            elif method == "tools/call":
                result = self.call(params["name"], params.get("arguments") or {})
            elif method == "ping":
                result = {}
            elif (remote := self.connected()) is not None:
                result = remote.rpc(method, params)
            else:
                return {"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": f"unknown method {method}"}}
        except Exception as error:  # surfaced to the agent as a tool error, like a real client
            if method == "tools/call":
                result = text_result(f"client error: {error}", error=True)
            else:
                return {"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32603, "message": str(error)}}
        return {"jsonrpc": "2.0", "id": message["id"], "result": result}


def main() -> int:
    args = sys.argv[1:]
    role = args[args.index("--role") + 1]
    state = Path(args[args.index("--state") + 1])
    shim = Shim(role, state)
    for line in sys.stdin:
        if not line.strip():
            continue
        reply = shim.handle(json.loads(line))
        if reply is not None:
            sys.stdout.write(json.dumps(reply) + "\n")
            sys.stdout.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
