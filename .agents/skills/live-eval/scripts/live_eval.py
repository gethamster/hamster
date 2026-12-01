#!/usr/bin/env python3
"""Drive a running `cargo dev` stack through its real System MCP, from the command line or a
scratch scenario file. Standard library only.

  live_eval.py status                       is the slot up, and which revision is it serving
  live_eval.py connect [--teammate] [--project ID] [--fresh]
                                            sign in, run OAuth, cache the MCP token
  live_eval.py call <tool> '<json args>'    one tools/call; prints structuredContent
  live_eval.py run <scenario.py> [args...]  run a scenario with the `ev` API (see SKILL.md)
  live_eval.py media <file> --target thread:<id> --caption '<one line>' [--side before|after --pair P]
                                            put a capture on a stack target as media; prints its id and link

The slot comes from SUPABUILD_DEV_SLOT (default 0). Tokens are cached under the slot's
state directory, never in the checkout, with private permissions.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import http.cookiejar
import json
import os
import runpy
import secrets
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

PROTOCOL = "2025-06-18"
WEB_BASE_PORT = 28765
PORT_STEP = 1000
REDIRECT = "http://127.0.0.1:9/callback"
ACCOUNTS = {False: "smoke:team-founder", True: "smoke:team-demo"}


class EvalError(Exception):
    """A step of the eval failed in a way the operator should see verbatim."""


def slot() -> int:
    raw = os.environ.get("SUPABUILD_DEV_SLOT", "0")
    if not raw.isdigit() or not 0 <= int(raw) <= 9:
        raise EvalError("SUPABUILD_DEV_SLOT must be 0-9")
    return int(raw)


def state_dir() -> Path:
    if os.environ.get("SUPABUILD_DEV_HOME"):
        return Path(os.environ["SUPABUILD_DEV_HOME"])
    name = "dev" if slot() == 0 else f"dev-{slot()}"
    return Path.home() / ".local/share/supabuild" / name


def origin() -> str:
    return os.environ.get("LIVE_EVAL_ORIGIN") or f"http://localhost:{WEB_BASE_PORT + slot() * PORT_STEP}"


def token_file(teammate: bool) -> Path:
    return state_dir() / "live-eval" / ("teammate.json" if teammate else "founder.json")


class Browser:
    """A cookie-keeping HTTP client for Studio's own sign-in and consent endpoints."""

    def __init__(self, base: str):
        self.base = base
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(self.jar), NoRedirect()
        )
        self.csrf = ""

    def send(self, method: str, path: str, body=None, form=None, headers=None):
        data, sent = None, {"Accept": "application/json", "Origin": self.base, **(headers or {})}
        if body is not None:
            data, sent["Content-Type"] = json.dumps(body).encode(), "application/json"
        if form is not None:
            data = urllib.parse.urlencode(form).encode()
            sent["Content-Type"] = "application/x-www-form-urlencoded"
        if method != "GET" and self.csrf:
            sent["X-Studio-CSRF"] = self.csrf
        request = urllib.request.Request(self.base + path, data=data, method=method, headers=sent)
        try:
            with self.opener.open(request, timeout=60) as response:
                return response.status, dict(response.headers), response.read()
        except urllib.error.HTTPError as error:
            return error.code, dict(error.headers), error.read()

    def json(self, method: str, path: str, body=None, form=None, expect=(200, 201)):
        status, _, raw = self.send(method, path, body=body, form=form)
        value = json.loads(raw or b"{}")
        if status not in expect:
            raise EvalError(f"{method} {path} returned {status}: {value.get('error') or raw[:300]!r}")
        return value


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def sign_in(browser: Browser, teammate: bool) -> dict:
    logins = state_dir() / "fixture/logins.json"
    if not logins.exists():
        raise EvalError(f"{logins} is missing: start this slot with `cargo dev` first")
    account = json.loads(logins.read_text())["accounts"].get(ACCOUNTS[teammate])
    if not account:
        raise EvalError(f"no {ACCOUNTS[teammate]} account in {logins}")
    config = browser.json("GET", "/auth/config")
    result = browser.json(
        "POST",
        "/auth/password",
        {"loginName": account["email"], "password": account["password"], "loginToken": config["loginToken"]},
    )
    if result.get("mfaRequired"):
        raise EvalError("the seeded account asks for MFA; sign in once in the browser to finish enrollment")
    session = browser.json("GET", "/auth/session")
    browser.csrf = session.get("csrfToken", "")
    return session


def connect(teammate: bool = False, project: str | None = None) -> dict:
    """Sign in, register an OAuth client, consent for one project and exchange the code."""
    browser = Browser(origin())
    session = sign_in(browser, teammate)
    projects = session.get("projects") or []
    chosen = project or (projects[0]["id"] if projects else None)
    if not chosen:
        raise EvalError("the account has no project yet: create one in Studio first")
    client = browser.json(
        "POST",
        "/oauth/register",
        {"client_name": "live-eval", "redirect_uris": [REDIRECT], "token_endpoint_auth_method": "none"},
    )
    verifier = secrets.token_urlsafe(48)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    query = {
        "response_type": "code",
        "client_id": client["client_id"],
        "redirect_uri": REDIRECT,
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        "state": secrets.token_hex(8),
        "scope": "system:access",
        "resource": origin() + "/mcp",
    }
    status, _, _ = browser.send("GET", "/oauth/authorize?" + urllib.parse.urlencode(query))
    if status not in (200, 302, 303):
        raise EvalError(f"GET /oauth/authorize returned {status}")
    approved = browser.json(
        "POST", "/oauth/authorize", {"request": query, "projectId": chosen, "approve": True}
    )
    code = urllib.parse.parse_qs(urllib.parse.urlparse(approved["redirectUrl"]).query)["code"][0]
    token = browser.json(
        "POST",
        "/oauth/token",
        form={
            "grant_type": "authorization_code",
            "client_id": client["client_id"],
            "redirect_uri": REDIRECT,
            "code": code,
            "code_verifier": verifier,
        },
    )
    record = {
        "origin": origin(),
        "project": chosen,
        "user": session["user"]["email"],
        "accessToken": token["access_token"],
        "expiresAt": time.time() + int(token.get("expires_in", 3600)) - 60,
    }
    path = token_file(teammate)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    path.write_text(json.dumps(record))
    path.chmod(0o600)
    return record


class Mcp:
    """One authenticated System MCP connection, the way a hosted client talks to it."""

    def __init__(self, teammate: bool = False, project: str | None = None):
        path = token_file(teammate)
        record = json.loads(path.read_text()) if path.exists() else None
        if not record or record["expiresAt"] < time.time() or record["origin"] != origin() or (
            project and record["project"] != project
        ):
            record = connect(teammate, project)
        self.record = record
        self.session_id = None
        self.next_id = 0
        self.rpc("initialize", {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "live-eval", "version": "1"}})
        self.notify("notifications/initialized")

    @property
    def project(self) -> str:
        return self.record["project"]

    def _post(self, message: dict):
        headers = {
            "Authorization": "Bearer " + self.record["accessToken"],
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": PROTOCOL,
        }
        if self.session_id:
            headers["Mcp-Session-Id"] = self.session_id
        request = urllib.request.Request(self.record["origin"] + "/mcp", data=json.dumps(message).encode(), headers=headers, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=300) as response:
                self.session_id = response.headers.get("Mcp-Session-Id") or self.session_id
                return response.headers.get("Content-Type", ""), response.read().decode()
        except urllib.error.HTTPError as error:
            raise EvalError(f"MCP {message.get('method')} returned {error.code}: {error.read()[:300]!r}") from error

    def notify(self, method: str):
        self._post({"jsonrpc": "2.0", "method": method})

    def rpc(self, method: str, params: dict) -> dict:
        self.next_id += 1
        kind, text = self._post({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        messages = (
            [json.loads(line[5:]) for line in text.splitlines() if line.startswith("data:")]
            if "event-stream" in kind
            else [json.loads(text)]
        )
        reply = next((m for m in messages if m.get("id") == self.next_id), None)
        if reply is None:
            raise EvalError(f"MCP {method} sent no reply")
        if "error" in reply:
            raise EvalError(f"MCP {method} failed: {reply['error']}")
        return reply["result"]

    def tools(self) -> list:
        return [tool["name"] for tool in self.rpc("tools/list", {})["tools"]]

    def call(self, tool: str, arguments: dict) -> dict:
        """The tool's structured result, with `isError` alongside."""
        result = self.rpc("tools/call", {"name": tool, "arguments": arguments})
        content = result.get("structuredContent")
        if content is None:
            text = "".join(part.get("text", "") for part in result.get("content", []))
            content = json.loads(text) if text.strip().startswith(("{", "[")) else {"text": text}
        return {"isError": result.get("isError", False), **(content if isinstance(content, dict) else {"result": content})}


class Eval:
    """What a scenario file gets as `ev`: the connection plus waiting and checking helpers."""

    def __init__(self, mcp: Mcp):
        self.mcp = mcp
        self.failures = []
        self.key_prefix = "live-" + secrets.token_hex(4)

    def key(self, name: str) -> str:
        """A fresh idempotency key for this run: `?key=` + ev.key('save')."""
        return f"{self.key_prefix}-{name}"

    def call(self, tool: str, **arguments) -> dict:
        result = self.mcp.call(tool, arguments)
        log("call", tool, arguments.get("path", ""), "->", "error" if result["isError"] else "ok")
        return result

    def wait(self, read_path: str, done, timeout: int = 900, every: int = 5) -> dict:
        """Re-read `read_path` until `done(result)` is true or `timeout` seconds pass."""
        deadline = time.time() + timeout
        while True:
            result = self.mcp.call("read", {"path": read_path})
            if done(result):
                return result
            if time.time() > deadline:
                raise EvalError(f"{read_path} did not settle in {timeout}s: {json.dumps(result)[:400]}")
            time.sleep(every)

    def wait_discovery(self, invocation: str, timeout: int = 900) -> dict:
        """Follow an ask until it is `completed`, `failed` or `input_required` (not `working`)."""
        return self.wait(f"discovery/{invocation}", lambda r: r.get("status") not in (None, "working"), timeout)

    def wait_thread(self, thread: str, timeout: int = 1800) -> dict:
        settled = {"completed", "done", "failed", "waiting", "blocked", "needs_input"}
        return self.wait(f"threads/{thread}", lambda r: str(r.get("status", r.get("state", ""))).lower() in settled, timeout)

    def share(self, file, caption: str, target: str, side: str | None = None, pair: str | None = None, poster: str | None = None) -> dict:
        """Put a capture on `target` (`thread:<id>`, `change:<id>`, or "" for none) as media; the
        item plus `link`. `poster` names a video's poster or the picture of a chart, table or prototype."""
        item = share_media(self.mcp, Path(file), caption, target, self.key(media_key(file)), side, pair, poster)
        log("media", item["id"], item.get("state", ""), item["link"])
        return item

    def expect(self, condition: bool, label: str, detail=None):
        log("PASS" if condition else "FAIL", label, "" if condition or detail is None else json.dumps(detail)[:600])
        if not condition:
            self.failures.append(label)


MEDIA_TYPES = (
    (b"\x89PNG\r\n\x1a\n", 0, "image/png"),
    (b"\xff\xd8\xff", 0, "image/jpeg"),
    (b"GIF8", 0, "image/gif"),
    (b"WEBP", 8, "image/webp"),
    (b"ftyp", 4, "video/mp4"),
    (b"\x1a\x45\xdf\xa3", 0, "video/webm"),
)


def media_type(data: bytes) -> str:
    for magic, offset, kind in MEDIA_TYPES:
        if data[offset : offset + len(magic)] == magic:
            return kind
    if data.removeprefix(b"\xef\xbb\xbf").lstrip()[:14].lower().startswith((b"<!doctype html", b"<html")):
        return "text/html"
    raise EvalError("not a PNG, JPEG, GIF, WebP, MP4 or WebM file, or an .html file")


def media_key(file: Path) -> str:
    return "media-" + "".join(c if c.isalnum() or c in "._-" else "-" for c in Path(file).name)[:60]


def share_media(mcp: Mcp, file: Path, caption: str, target: str, key: str, side: str | None = None, pair: str | None = None, poster: str | None = None) -> dict:
    """Create a media item on `target`, upload `file` to its one-time link, and return the item
    with `link`, its signed-in Studio address for citing in reports."""
    data = Path(file).read_bytes()
    query = {"key": key, "type": media_type(data), "size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    query.update({name: value for name, value in (("target", target), ("side", side), ("pair", pair), ("poster", poster)) if value})
    created = mcp.call("create", {"path": "media?" + urllib.parse.urlencode(query, safe="/:,"), "body": caption})
    if created["isError"]:
        raise EvalError(f"create media failed: {json.dumps(created)[:400]}")
    item = created["media"]
    if created.get("uploadUrl"):
        request = urllib.request.Request(created["uploadUrl"], data=data, method="PUT", headers={"Content-Type": query["type"]})
        try:
            with urllib.request.urlopen(request, timeout=300) as response:
                item = json.loads(response.read())["media"]
        except urllib.error.HTTPError as error:
            raise EvalError(f"upload returned {error.code}: {error.read()[:300]!r}") from error
    return {**item, "link": f"{mcp.record['origin']}/api/v1/media/{item['id']}"}


def log(*parts):
    print(" ".join(str(part) for part in parts if part != ""), flush=True)


def status():
    base = origin()
    revision = subprocess.run(["git", "rev-parse", "--short", "HEAD"], capture_output=True, text=True).stdout.strip()
    try:
        with urllib.request.urlopen(base + "/auth/config", timeout=5) as response:
            up = response.status == 200
    except (urllib.error.URLError, OSError):
        up = False
    print(json.dumps({"slot": slot(), "origin": base, "up": up, "stateDir": str(state_dir()), "checkoutRevision": revision}))
    return 0 if up else 1


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("status")
    connecting = commands.add_parser("connect")
    calling = commands.add_parser("call")
    running = commands.add_parser("run")
    sharing = commands.add_parser("media")
    for command in (connecting, calling, running, sharing):
        command.add_argument("--teammate", action="store_true", help="act as the seeded teammate, not the founder")
        command.add_argument("--project", help="project id (default: the account's first project)")
    connecting.add_argument("--fresh", action="store_true", help="ignore the cached token")
    calling.add_argument("tool")
    calling.add_argument("arguments", nargs="?", default="{}")
    running.add_argument("scenario", type=Path)
    running.add_argument("rest", nargs=argparse.REMAINDER)
    sharing.add_argument("file", type=Path)
    sharing.add_argument("--target", required=True, help="thread:<id>, change:<id> or release:<build id>")
    sharing.add_argument("--caption", required=True, help="one line of at most 200 characters")
    sharing.add_argument("--side", choices=["before", "after"])
    sharing.add_argument("--pair")
    sharing.add_argument("--key", help="idempotency key (default: one per file and run)")
    args = parser.parse_args(argv)
    try:
        if args.command == "status":
            return status()
        if args.command == "connect":
            if args.fresh:
                token_file(args.teammate).unlink(missing_ok=True)
            record = Mcp(args.teammate, args.project).record
            print(json.dumps({"origin": record["origin"], "user": record["user"], "project": record["project"]}))
            return 0
        mcp = Mcp(args.teammate, args.project)
        if args.command == "call":
            print(json.dumps(mcp.call(args.tool, json.loads(args.arguments)), indent=2))
            return 0
        if args.command == "media":
            key = args.key or f"{media_key(args.file)}-{secrets.token_hex(4)}"
            item = share_media(mcp, args.file, args.caption, args.target, key, args.side, args.pair)
            print(json.dumps({"id": item["id"], "state": item.get("state"), "link": item["link"]}))
            return 0
        ev = Eval(mcp)
        sys.argv = [str(args.scenario), *args.rest]
        runpy.run_path(str(args.scenario), init_globals={"ev": ev}, run_name="__main__")
        log("RESULT", "FAIL" if ev.failures else "PASS", ", ".join(ev.failures))
        return 1 if ev.failures else 0
    except EvalError as error:
        print(f"live-eval: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
