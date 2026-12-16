"""The agent kit's Git credential helper for a Hamster instance's Our Git (decision `c54d5743`).

Git runs it as `hooks.py git-credential --origin <instance origin> <get|store|erase>`, for the
instance's Git address only (`credential.<origin>/git.helper`, which `configure` writes):

- `get` returns the member's Git connection token from the keychain. When there is none, it
  has expired, or Studio no longer accepts it (revoked), it signs Git in once in the browser:
  OAuth 2.0 with PKCE (client `hamster-git`, resource `<origin>/git`, scope `git:write`), with
  a redirect to a loopback port it listens on. The member approves on Studio's consent page.
  A machine with no browser (an SSH session, Linux with no display, a loopback port it cannot
  open, or `HAMSTER_OSS_GIT_SIGN_IN=device`) uses the device sign-in instead (RFC 8628): the
  helper prints a short code and Studio's `/device` address, and the member approves in a
  browser on any other device while the helper waits.
- `store` does nothing: the helper keeps the token when it is issued.
- `erase` forgets the token Git says failed.

`hooks.py git-logout --origin <origin>` revokes the token at Studio (`/oauth/revoke`) and
forgets it. `status` reports what is stored, without the token, for doctor.

Where the token is kept, in order: the macOS Keychain (`security`), the Secret Service on Linux
(`secret-tool`, libsecret), else `~/.hamster-oss/git-credentials.json` with mode 0600. Set
`HAMSTER_OSS_GIT_STORE=file` to use the file. The token never goes on a command line, in a
remote address or in `.git/config`. Standard library only.
"""

import base64
import contextlib
import datetime as dt
import hashlib
import html
import http.server
import json
import os
import platform
import re
import secrets
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import webbrowser
from pathlib import Path

CLIENT_ID = "hamster-git"
USER_AGENT = f"{CLIENT_ID}/1.0"
SERVICE = "hamster-oss-git"
USERNAME = "hamster-oss"
SCOPE = "git:write"
DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code"
# Sign in again this long before the token expires, so a push does not race the expiry.
EXPIRY_MARGIN = dt.timedelta(minutes=5)
WARN_DAYS = 3
APPROVAL_SECONDS = 300
PROBE_SECONDS = 10


class HelperError(Exception):
    """A failure Git shows the person on stderr."""


class NoBrowser(HelperError):
    """This machine cannot finish a browser sign-in: the device sign-in takes over."""


def normal_origin(origin):
    """`https://host[:port]` with no path or trailing slash; refuses anything else."""
    match = re.match(r"^(https?)://([^/?#\s]+)/?$", (origin or "").strip(), re.I)
    if not match:
        raise HelperError("Give the instance origin, for example --origin https://acme.tryhamster.dev")
    return f"{match.group(1).lower()}://{match.group(2).lower()}"


def git_base(origin):
    """Where the instance serves Git: what `credential.<base>.helper` is scoped to."""
    return f"{normal_origin(origin)}/git"


def _home():
    base = os.environ.get("HAMSTER_OSS_HOME")
    return Path(base) if base else Path.home() / ".hamster-oss"


# ------------------------------------------------------------------ token stores


def _record(value):
    """`token|expires epoch|scope` → dict; anything else → None."""
    parts = (value or "").strip().split("|")
    if len(parts) != 3 or not parts[0].startswith("hog_") or not parts[1].isdigit():
        return None
    return {"token": parts[0], "expiresAt": int(parts[1]), "scope": parts[2]}


def _line(record):
    line = f"{record['token']}|{int(record['expiresAt'])}|{record['scope']}"
    if not re.fullmatch(r"hog_[A-Za-z0-9_-]+\|\d+\|[a-z:]+", line):
        raise HelperError("Your Hamster instance returned a Git token in a form this helper does not know.")
    return line


def _run(args, stdin=None):
    try:
        done = subprocess.run(args, input=stdin, capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.SubprocessError):
        return None
    return done


class FileStore:
    """`~/.hamster-oss/git-credentials.json`, mode 0600: the documented fallback."""

    name = "file"

    def __init__(self, path=None):
        self.path = Path(path) if path else _home() / "git-credentials.json"

    def _all(self):
        try:
            data = json.loads(self.path.read_text())
        except (OSError, ValueError):
            return {}
        return data if isinstance(data, dict) else {}

    def get(self, origin):
        return _record(self._all().get(origin))

    def put(self, origin, record):
        data = {**self._all(), origin: _line(record)}
        self._write(data)

    def delete(self, origin):
        data = self._all()
        if origin in data:
            self._write({k: v for k, v in data.items() if k != origin})

    def _write(self, data):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        temporary = self.path.with_suffix(".tmp")
        descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(descriptor, "w") as handle:
            json.dump(data, handle, indent=2)
        os.chmod(temporary, 0o600)
        os.replace(temporary, self.path)


class MacKeychain:
    """The login keychain, through `security`. The secret goes on stdin, never argv."""

    name = "macos-keychain"

    @staticmethod
    def available():
        return platform.system() == "Darwin" and shutil.which("security") is not None

    @staticmethod
    def _service(origin):
        return f"{SERVICE} {origin}"

    def get(self, origin):
        done = _run(["security", "find-generic-password", "-a", USERNAME,
                     "-s", self._service(origin), "-w"])
        return _record(done.stdout) if done and done.returncode == 0 else None

    def put(self, origin, record):
        # `security -i` reads its command from stdin; the value has no spaces or quotes.
        command = (f'add-generic-password -U -a {USERNAME} -s "{self._service(origin)}" '
                   f'-l "Hamster Git ({origin})" -w {_line(record)}\n')
        done = _run(["security", "-i"], stdin=command)
        if not done or done.returncode != 0 or "error" in (done.stderr or "").lower():
            raise HelperError("The macOS Keychain refused to keep the Git token. "
                              "Unlock it, or set HAMSTER_OSS_GIT_STORE=file.")

    def delete(self, origin):
        _run(["security", "delete-generic-password", "-a", USERNAME, "-s", self._service(origin)])


class SecretService:
    """libsecret's Secret Service on Linux, through `secret-tool`."""

    name = "secret-service"

    @staticmethod
    def available():
        if platform.system() != "Linux" or shutil.which("secret-tool") is None:
            return False
        # A session without a Secret Service (SSH, containers) answers with an error.
        done = _run(["secret-tool", "search", "service", SERVICE, "probe", "1"])
        return done is not None and done.returncode in (0, 1) and "error" not in (
            done.stderr or "").lower()

    def get(self, origin):
        done = _run(["secret-tool", "lookup", "service", SERVICE, "origin", origin])
        return _record(done.stdout) if done and done.returncode == 0 else None

    def put(self, origin, record):
        done = _run(["secret-tool", "store", f"--label=Hamster Git ({origin})",
                     "service", SERVICE, "origin", origin], stdin=_line(record))
        if not done or done.returncode != 0:
            raise HelperError("The Secret Service refused to keep the Git token. "
                              "Set HAMSTER_OSS_GIT_STORE=file to keep it in a 0600 file.")

    def delete(self, origin):
        _run(["secret-tool", "clear", "service", SERVICE, "origin", origin])


def token_store():
    """The keychain for this system, else the 0600 file."""
    choice = os.environ.get("HAMSTER_OSS_GIT_STORE", "").strip().lower()
    if choice == "file":
        return FileStore()
    for kind in (MacKeychain, SecretService):
        if kind.available():
            return kind()
    return FileStore()


# ------------------------------------------------------------------ Studio calls


def _now():
    return dt.datetime.now(dt.timezone.utc)


def _expired(record, now):
    expires = dt.datetime.fromtimestamp(record["expiresAt"], dt.timezone.utc)
    return expires - EXPIRY_MARGIN <= now


def _basic(token):
    return "Basic " + base64.b64encode(f"{USERNAME}:{token}".encode()).decode()


def probe(base, token, path="/api/v1/me", opener=urllib.request.urlopen):
    """Studio's answer to the token on a small Git request: the HTTP status, or None when it
    cannot be reached. 401 means the token is revoked or expired; anything else means Studio
    still knows it."""
    request = urllib.request.Request(base.rstrip("/") + path,
                                     headers={"Authorization": _basic(token), "User-Agent": USER_AGENT})
    try:
        with opener(request, timeout=PROBE_SECONDS) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code
    except (urllib.error.URLError, OSError, ValueError):
        return None


def _post_form(url, fields, opener=urllib.request.urlopen):
    body = urllib.parse.urlencode(fields).encode()
    request = urllib.request.Request(url, data=body, headers={
        "User-Agent": USER_AGENT, "Content-Type": "application/x-www-form-urlencoded", "Accept": "application/json"})
    try:
        with opener(request, timeout=30) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as error:
        try:
            return error.code, json.loads(error.read() or b"{}")
        except ValueError:
            return error.code, {}
    except (urllib.error.URLError, OSError) as error:
        raise HelperError(f"Your Hamster instance at {url} cannot be reached: {error}") from error


def machine_label():
    return (socket.gethostname().split(".")[0] or platform.node() or "this machine")[:120]


def pkce_pair():
    verifier = secrets.token_urlsafe(64)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest())
    return verifier, challenge.rstrip(b"=").decode()


def authorize_url(origin, redirect_uri, challenge, state, label):
    query = urllib.parse.urlencode({
        "response_type": "code", "client_id": CLIENT_ID, "redirect_uri": redirect_uri,
        "code_challenge": challenge, "code_challenge_method": "S256", "state": state,
        "resource": git_base(origin), "scope": SCOPE, "label": label,
    })
    return f"{origin}/oauth/authorize?{query}"


_PAGE = ("<!doctype html><meta charset=utf-8><title>Hamster Git</title>"
         "<body style='font-family:system-ui;max-width:32rem;margin:4rem auto'>"
         "<h1>{title}</h1><p>{text}</p></body>")


class _Callback(http.server.BaseHTTPRequestHandler):
    result = None

    def do_GET(self):  # noqa: N802 - the http.server interface
        url = urllib.parse.urlsplit(self.path)
        if url.path != "/callback":
            self.send_error(404)
            return
        query = dict(urllib.parse.parse_qsl(url.query))
        server = self.server
        ok = query.get("state") == server.expected_state and "code" in query
        if ok and query.get("iss") and query["iss"].rstrip("/") != server.origin:
            ok = False
        server.answer = query if ok else {"error": query.get("error") or "invalid_state"}
        title, text = (("Git is signed in", "You can close this tab and go back to Git.") if ok
                       else ("Git was not signed in",
                             "Run the Git command again to start a new approval."))
        body = _PAGE.format(title=html.escape(title), text=html.escape(text)).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        server.done.set()

    def log_message(self, *args):
        pass


def _say(text):
    print(f"Hamster: {text}", file=sys.stderr, flush=True)


def _issued(status, body):
    """The token record from Studio's `/oauth/token` answer, or a HelperError."""
    token = body.get("access_token") if status == 200 else None
    if not isinstance(token, str) or not token.startswith("hog_"):
        raise HelperError(f"Your Hamster instance did not issue a Git token ({body.get('error', status)}). "
                          "Run the Git command again.")
    expires_in = int(body.get("expires_in") or 0)
    return {"token": token, "expiresAt": int(_now().timestamp()) + expires_in,
            "scope": str(body.get("scope") or SCOPE)}


def browser_approval(origin, opener=urllib.request.urlopen, open_browser=webbrowser.open,
                     seconds=None):
    """Signs Git in once in the browser and returns the token record. Raises NoBrowser when
    the loopback port cannot be opened or no browser starts."""
    seconds = seconds or int(os.environ.get("HAMSTER_OSS_GIT_APPROVAL_SECONDS") or APPROVAL_SECONDS)
    try:
        server = http.server.HTTPServer(("127.0.0.1", 0), _Callback)
    except OSError as error:
        raise NoBrowser(f"no loopback port: {error}") from error
    server.expected_state = secrets.token_urlsafe(24)
    server.origin = origin
    server.answer = None
    server.done = threading.Event()
    redirect_uri = f"http://127.0.0.1:{server.server_address[1]}/callback"
    verifier, challenge = pkce_pair()
    url = authorize_url(origin, redirect_uri, challenge, server.expected_state, machine_label())
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        opened = False
        with contextlib.suppress(Exception):
            opened = open_browser(url)
        if not opened:
            raise NoBrowser("no browser started")
        _say(f"Approve Git access for {origin} in your browser. If it does not open, open:\n{url}")
        if not server.done.wait(seconds):
            raise HelperError("Git was not approved in the browser in time. Run the Git command again.")
    finally:
        server.shutdown()
        server.server_close()
    answer = server.answer or {}
    if "code" not in answer:
        raise HelperError(f"Git was not approved ({answer.get('error', 'no answer')}). "
                          "Run the Git command again to start a new approval.")
    return _issued(*_post_form(f"{origin}/oauth/token", {
        "grant_type": "authorization_code", "client_id": CLIENT_ID, "redirect_uri": redirect_uri,
        "code": answer["code"], "code_verifier": verifier, "resource": git_base(origin),
    }, opener))


def headless(environ=None, system=None):
    """True when a browser on this machine cannot finish the sign-in: an SSH session, or Linux
    with no display. `HAMSTER_OSS_GIT_SIGN_IN=device|browser` decides instead."""
    environ = os.environ if environ is None else environ
    choice = environ.get("HAMSTER_OSS_GIT_SIGN_IN", "").strip().lower()
    if choice in ("device", "browser"):
        return choice == "device"
    if environ.get("SSH_CONNECTION") or environ.get("SSH_TTY"):
        return True
    no_display = not (environ.get("DISPLAY") or environ.get("WAYLAND_DISPLAY"))
    return (system or platform.system()) == "Linux" and no_display


def device_approval(origin, opener=urllib.request.urlopen, sleep=time.sleep,
                    clock=time.monotonic):
    """Signs Git in with the device sign-in: prints a code and an address, then waits while
    the member approves in a browser elsewhere. Returns the token record."""
    status, body = _post_form(f"{origin}/oauth/device_authorization", {
        "client_id": CLIENT_ID, "scope": SCOPE, "resource": git_base(origin),
        "label": machine_label()}, opener)
    device_code = body.get("device_code") if status == 200 else None
    if not isinstance(device_code, str) or not body.get("user_code"):
        raise HelperError(f"Your Hamster instance did not start a device sign-in ({body.get('error', status)}). "
                          "Run the Git command again.")
    interval = max(int(body.get("interval") or 5), 1)
    deadline = clock() + int(body.get("expires_in") or 600)
    address = body.get("verification_uri") or f"{origin}/device"
    _say(f"Approve Git access for {origin} from any browser: open {address} and enter the "
         f"code {body['user_code']}. Or open:\n{body.get('verification_uri_complete') or address}")
    while clock() < deadline:
        sleep(interval)
        status, answer = _post_form(f"{origin}/oauth/token", {
            "grant_type": DEVICE_GRANT, "client_id": CLIENT_ID, "device_code": device_code},
            opener)
        error = answer.get("error") if status != 200 else None
        if error == "authorization_pending":
            continue
        if error == "slow_down":
            interval += 5
            continue
        if error == "access_denied":
            raise HelperError("Git access was denied on the approval page. "
                              "Run the Git command again to ask again.")
        if error == "expired_token":
            break
        return _issued(status, answer)
    raise HelperError("The code expired before it was approved. "
                      "Run the Git command again for a new code.")


def sign_in(origin, opener=urllib.request.urlopen, open_browser=webbrowser.open,
            sleep=time.sleep):
    """The browser sign-in, or the device sign-in on a machine with no browser."""
    if not headless():
        try:
            return browser_approval(origin, opener, open_browser)
        except NoBrowser:
            pass
    return device_approval(origin, opener, sleep)


# ------------------------------------------------------------------ helper verbs


@contextlib.contextmanager
def _approval_lock():
    """One browser approval at a time on this machine (Git can ask in parallel)."""
    path = _home() / "git-approval.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "a") as handle:
        try:
            import fcntl  # noqa: PLC0415 - not on Windows

            fcntl.flock(handle, fcntl.LOCK_EX)
        except ImportError:
            pass
        yield


def _read_request(stream):
    fields = {}
    for line in stream:
        line = line.rstrip("\n")
        if not line:
            break
        key, _, value = line.partition("=")
        fields[key] = value
    return fields


def _matches(origin, fields):
    """Git asks for this instance's host (the config scopes it; this double-checks)."""
    scheme, _, host = origin.partition("://")
    return fields.get("protocol", "").lower() == scheme and fields.get("host", "").lower() == host


def usable(origin, store, now=None, check=probe):
    """The stored record when it is live: present, not about to expire, and not refused."""
    record = store.get(origin)
    if record is None or _expired(record, now or _now()):
        return None
    if check(git_base(origin), record["token"]) == 401:
        store.delete(origin)
        return None
    return record


def get(origin, fields, store, approve=sign_in, check=probe, now=None):
    if not _matches(origin, fields):
        return None
    record = usable(origin, store, now, check)
    if record is None:
        if os.environ.get("HAMSTER_OSS_GIT_NO_BROWSER"):
            return None
        with _approval_lock():
            # Another Git process may have finished an approval while this one waited.
            record = usable(origin, store, now, check) or approve(origin)
            store.put(origin, record)
    return {"username": USERNAME, "password": record["token"],
            "password_expiry_utc": str(record["expiresAt"])}


def erase(origin, fields, store):
    if not _matches(origin, fields):
        return
    record = store.get(origin)
    if record and fields.get("password") in (None, "", record["token"]):
        store.delete(origin)


def credential(action, origin, stdin=None, stdout=None, store=None, **kwargs):
    """`git-credential <action>`: Git's credential helper protocol on stdin and stdout."""
    origin = normal_origin(origin)
    store = store or token_store()
    fields = _read_request(stdin or sys.stdin)
    if action == "get":
        answer = get(origin, fields, store, **kwargs)
        if answer:
            (stdout or sys.stdout).write("".join(f"{k}={v}\n" for k, v in answer.items()))
    elif action == "erase":
        erase(origin, fields, store)
    # `store`: the helper keeps the token when it is issued.


def logout(origin, store=None, opener=urllib.request.urlopen):
    """Revokes the stored token at Studio and forgets it."""
    origin = normal_origin(origin)
    store = store or token_store()
    record = store.get(origin)
    revoked = None
    if record:
        try:
            status, _ = _post_form(f"{origin}/oauth/revoke", {"token": record["token"]}, opener)
            revoked = status == 200
        except HelperError:
            revoked = False
        store.delete(origin)
    return {"origin": origin, "hadToken": record is not None, "revoked": revoked,
            "store": store.name}


def status(origin, store=None, now=None):
    """What is stored for the origin, without the token."""
    origin = normal_origin(origin)
    store = store or token_store()
    now = now or _now()
    record = store.get(origin)
    report = {"store": store.name, "token": record is not None}
    if record:
        expires = dt.datetime.fromtimestamp(record["expiresAt"], dt.timezone.utc)
        report.update({
            "scope": record["scope"],
            "expiresAt": expires.isoformat().replace("+00:00", "Z"),
            "expired": _expired(record, now),
            "expiresSoon": expires - now <= dt.timedelta(days=WARN_DAYS),
        })
    return report


# ------------------------------------------------------------------ git config


def helper_command(hooks_py, origin):
    return f'!python3 "{hooks_py}" git-credential --origin {normal_origin(origin)}'


def _git_config(*args):
    return _run(["git", "config", "--global", *args])


def configured(origin):
    """The helpers Git runs for the instance's Git address, in order."""
    key = f"credential.{git_base(origin)}.helper"
    done = _git_config("--get-all", key)
    return done.stdout.splitlines() if done and done.returncode == 0 else []


def configure(origin, hooks_py):
    """Points Git at this helper for the instance's Git address only. The empty first value
    clears helpers set more widely (osxkeychain, store), so they cannot answer with an old
    token for this host."""
    base = git_base(origin)
    _git_config("--unset-all", f"credential.{base}.helper")
    for value in ("", helper_command(hooks_py, origin)):
        done = _git_config("--add", f"credential.{base}.helper", value)
        if not done or done.returncode != 0:
            raise HelperError(f"git config could not set the helper for {base}: "
                              f"{(done.stderr if done else '').strip()}")
    return {"gitAddress": base, "helper": helper_command(hooks_py, origin)}


def unconfigure(origin, hooks_py):
    """Remove only the kit's reset and helper, preserving other settings at this address."""
    base = git_base(origin)
    helpers = configured(origin)
    command = helper_command(hooks_py, origin)
    if command not in helpers:
        return {"gitAddress": base, "removed": True}
    key = f"credential.{base}.helper"
    # If someone added their own helpers, leave their order and reset policy intact.
    args = [key] if helpers == ["", command] else ["--fixed-value", key, command]
    done = _git_config("--unset-all", *args)
    return {"gitAddress": base, "removed": bool(done and done.returncode == 0)}


def ls_remote(clone_url, timeout=60):
    """`git ls-remote` of one repository, never opening the browser: proves the stored token
    and Read Git."""
    environ = {**os.environ, "GIT_TERMINAL_PROMPT": "0", "HAMSTER_OSS_GIT_NO_BROWSER": "1",
               "GIT_ASKPASS": "", "SSH_ASKPASS": ""}
    try:
        done = subprocess.run(["git", "ls-remote", "--heads", clone_url], capture_output=True,
                              text=True, timeout=timeout, env=environ)
    except (OSError, subprocess.SubprocessError) as error:
        return {"ok": False, "detail": str(error)}
    detail = (done.stderr or "").strip().splitlines()
    return {"ok": done.returncode == 0, "detail": detail[-1] if detail else ""}
