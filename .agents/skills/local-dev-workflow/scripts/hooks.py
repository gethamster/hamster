#!/usr/bin/env python3
"""Session hooks for the local-dev-workflow skill (Claude Code and Codex).

`hooks.py start --client claude|codex` runs at session start and adds context that
tells the agent to read the team's Supabuild first and to check for overlapping work.
`hooks.py stop --client claude|codex` runs when the agent ends a turn and asks it,
once per reason and session, to join larger work's thread and keep lessons and close-out
current.
`hooks.py signed-in --url <mcp url>` records a fresh sign-in, so a later session start
can say when the 30-day connection is about to expire. The instance root gives the
connection's real end; the hook cannot read it, so it tells the agent to, and keeps the
recorded date as the fallback for an instance that does not say.

Both read the hook's JSON on stdin and never fail the session: any error, a missing
Supabuild connection, `SUPABUILD_LOCAL_DEV=off` or a Supabuild delivery environment
makes them exit 0 quietly.

Supabuild delivery runs this loop natively, so the hooks stay silent inside it. Signals,
from oss-system's agent code (any one is enough):
- `IS_SANDBOX=1`: set on every coding harness a delivery thread starts (Claude Code,
  Codex, Cursor, built-in) in `apps/agent/src/coding.rs` (`command_with`), and passed on
  to its shell commands by `apps/agent/src/native_coding/tools.rs` (`PASSED_ON`).
- `SYSTEM_AGENT_ROLE` set: the agent process's role, discovery or delivery
  (`apps/agent/src/main.rs`); cleared for the harness, kept as a second guard.
- `/sandbox/.coding` or `/sandbox/.system-minion` exists: a thread sandbox's coding
  state and delivery state (`coding.rs` ROOT, `provider_environment.rs` PATH), next to its
  checkouts in `/sandbox/app` and `/sandbox/repos`.
- `/workspace/.system-template-ready` exists: Chief's team workspace sandbox
  (`apps/agent/src/ax/backend.rs`), whose files live under `/workspace`.
Paths alone (`/workspace`, `/workspaces`) are not used: dev containers use them too.
Standard library only, so they run on any machine with Python 3.9 or newer.
"""

import argparse
import datetime as dt
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

SKILL = "local-dev-workflow"
WORK_DIR = ".supabuild"
WORK_FILE = "work.md"
NAGS_FILE = ".nags.json"
DEFAULT_URL = re.compile(r"^https://[a-z0-9-]+\.tryhamster\.dev/mcp/?$")
SIGNIN_DAYS = 30
SIGNIN_WARN_DAYS = 3
UNTRACKED_FEATURE_FILES = 3
MAIN_BRANCHES = {"main", "master"}


# ---------------------------------------------------------------- environment


def git(cwd, *args):
    """Run git in `cwd`; return stripped stdout, or None when it fails."""
    try:
        done = subprocess.run(
            ["git", *args], cwd=cwd, capture_output=True, text=True, timeout=5
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return done.stdout.strip() if done.returncode == 0 else None


def repo_root(cwd):
    root = git(cwd, "rev-parse", "--show-toplevel")
    return Path(root) if root else None


def current_branch(root):
    return git(root, "branch", "--show-current") or ""


def instance_matcher():
    """A self-hosted install sets SUPABUILD_MCP_URL to its exact MCP address."""
    custom = os.environ.get("SUPABUILD_MCP_URL", "").strip().rstrip("/")
    if custom:
        return lambda url: url.rstrip("/") == custom
    return lambda url: bool(DEFAULT_URL.match(url))


def instance_name(url):
    match = re.match(r"^https://([^./]+)\.", url)
    return match.group(1) if match else url


def _servers_in(mapping):
    if not isinstance(mapping, dict):
        return []
    found = []
    for name, server in mapping.items():
        if isinstance(server, dict) and isinstance(server.get("url"), str):
            found.append((name, server["url"]))
    return found


def claude_servers(root, home):
    """HTTP MCP servers Claude Code would load for this checkout."""
    found = []
    project = root / ".mcp.json"
    if project.is_file():
        found += _servers_in(_load_json(project).get("mcpServers"))
    config = _load_json(home / ".claude.json")
    found += _servers_in(config.get("mcpServers"))
    projects = config.get("projects") or {}
    for path in {str(root), os.path.realpath(root)}:
        found += _servers_in((projects.get(path) or {}).get("mcpServers"))
    return found


def codex_servers(root, home):
    """HTTP MCP servers in the user's and the project's Codex config.toml."""
    found = []
    codex_home = Path(os.environ.get("CODEX_HOME") or home / ".codex")
    for config in (codex_home / "config.toml", root / ".codex" / "config.toml"):
        if config.is_file():
            found += _toml_servers(config.read_text(errors="replace"))
    return found


def _toml_servers(text):
    try:
        import tomllib  # Python 3.11+

        return _servers_in(tomllib.loads(text).get("mcp_servers"))
    except ImportError:
        pass
    except Exception:  # noqa: BLE001 - a broken config is "not configured"
        return []
    # Python 3.9/3.10: read `[mcp_servers.<name>]` tables and their `url = "..."`.
    found, name = [], None
    for line in text.splitlines():
        table = re.match(r"^\s*\[mcp_servers\.([^\].]+)\]\s*$", line)
        if table:
            name = table.group(1).strip("\"'")
            continue
        if line.lstrip().startswith("["):
            name = None
            continue
        url = re.match(r"^\s*url\s*=\s*[\"']([^\"']+)[\"']", line)
        if name and url:
            found.append((name, url.group(1)))
    return found


def _load_json(path):
    try:
        value = json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return {}
    return value if isinstance(value, dict) else {}


def find_instance(client, root, home):
    """The (server name, URL) of the configured Supabuild MCP server, or None."""
    matches = instance_matcher()
    servers = claude_servers(root, home) if client == "claude" else codex_servers(root, home)
    for name, url in servers:
        if matches(url):
            return name, url
    return None


def signin_age_days(url, home, now):
    """Days since the skill recorded a sign-in for `url`, or None when unknown."""
    base = Path(os.environ.get("XDG_CONFIG_HOME") or home / ".config")
    record = _load_json(base / "supabuild" / "signins.json").get(url.rstrip("/"))
    if not isinstance(record, str):
        return None
    try:
        signed = dt.datetime.fromisoformat(record.replace("Z", "+00:00"))
    except ValueError:
        return None
    if signed.tzinfo is None:
        signed = signed.replace(tzinfo=dt.timezone.utc)
    return (now - signed).total_seconds() / 86400


def record_signin(url, home, now):
    url = url.strip().rstrip("/")
    if not url.startswith("https://"):
        raise SystemExit("Give the MCP address, for example --url https://foundry.tryhamster.dev/mcp")
    base = Path(os.environ.get("XDG_CONFIG_HOME") or home / ".config")
    path = base / "supabuild" / "signins.json"
    records = _load_json(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps({**records, url: now.isoformat()}, indent=2) + "\n")
    return {"recorded": url, "expires": (now + dt.timedelta(days=SIGNIN_DAYS)).date().isoformat()}


DELIVERY_MARKERS = (
    "/sandbox/.coding",
    "/sandbox/.system-minion",
    "/workspace/.system-template-ready",
)


def in_delivery(environ, exists):
    """True inside a Supabuild delivery thread sandbox or Chief's workspace."""
    if environ.get("IS_SANDBOX") == "1" or environ.get("SYSTEM_AGENT_ROLE"):
        return True
    return any(exists(marker) for marker in DELIVERY_MARKERS)


# ------------------------------------------------------------------ work file


def ensure_work_dir(root):
    """Create the work folder; it ignores itself, so nothing in it is committed."""
    folder = root / WORK_DIR
    folder.mkdir(exist_ok=True)
    ignore = folder / ".gitignore"
    if not ignore.exists():
        ignore.write_text("*\n")
    return folder


def read_work(root):
    path = root / WORK_DIR / WORK_FILE
    try:
        text = path.read_text()
    except OSError:
        return None
    return {"path": path, "text": text, **parse_work(text)}


def parse_work(text):
    """Header fields and the checkbox items of each `## Section`."""
    fields, sections, current = {}, {}, None
    for line in text.splitlines():
        heading = re.match(r"^##\s+(.+?)\s*$", line)
        if heading:
            current = heading.group(1).strip().lower()
            sections.setdefault(current, [])
            continue
        if current is None:
            field = re.match(r"^([a-z][a-z-]*):\s*(.*?)\s*$", line)
            if field:
                fields[field.group(1)] = field.group(2)
            continue
        item = re.match(r"^\s*[-*]\s+\[([ xX])\]\s+(.*?)\s*$", line)
        if item:
            sections[current].append((item.group(1) != " ", item.group(2)))
    return {"fields": fields, "sections": sections}


def open_items(work, section):
    return [text for done, text in work["sections"].get(section, []) if not done]


# --------------------------------------------------------------- branch state


def merge_base(root):
    for base in ("origin/main", "main", "origin/master", "master"):
        found = git(root, "merge-base", "HEAD", base)
        if found:
            return found
    return None


def changed_files(root):
    """Files this branch changed against main, committed or not, plus untracked."""
    base = merge_base(root)
    names = set()
    if base:
        names.update((git(root, "diff", "--name-only", base) or "").splitlines())
    names.update(
        (git(root, "ls-files", "--others", "--exclude-standard") or "").splitlines()
    )
    return sorted(n for n in names if n and not n.startswith(WORK_DIR + "/"))


def pushed(root):
    """True when the branch has an upstream and nothing left to push."""
    if git(root, "rev-parse", "--abbrev-ref", "@{upstream}") is None:
        return False
    return git(root, "rev-list", "--count", "@{upstream}..HEAD") == "0"


# -------------------------------------------------------------------- start


def start_context(client, root, home, now):
    branch = current_branch(root)
    found = find_instance(client, root, home)
    if not found:
        return (
            f"Supabuild is not connected in this {client_label(client)} checkout. "
            "Carry on with the developer's request. Mention once, in one plain line, "
            "that you can connect their team's Supabuild so local work shows up "
            f"there, and follow the setup step of the {SKILL} skill only if they say "
            "yes. Never block their work on it."
        )
    name, url = found
    lines = [
        f"Supabuild instance '{instance_name(url)}' is configured for this session "
        f"(MCP server '{name}'). Follow the {SKILL} skill, and speak to the "
        "developer in plain words, never naming tools, files, paths or ids.",
        "First read the instance root and tell the developer, in plain words, how "
        "many teammate messages are waiting (including none).",
        "The instance root says when this sign-in ends; if it says the end is near, "
        "tell the developer once and offer to reconnect.",
    ]
    age = signin_age_days(url, home, now)
    if age is not None and age >= SIGNIN_DAYS:
        lines.append(
            "The sign-in recorded on this machine is older than 30 days and has "
            "expired: offer to reconnect before anything else (setup step of the "
            "skill), unless the instance root gives a later end."
        )
    elif age is not None and age >= SIGNIN_DAYS - SIGNIN_WARN_DAYS:
        left = max(0, round(SIGNIN_DAYS - age))
        lines.append(
            f"By the sign-in recorded on this machine, it expires in about {left} "
            "day(s) and does not renew: if the instance root gives no end, mention "
            "it once and offer to reconnect."
        )
    lines.append(
        "If a call is refused as unauthorized, the sign-in has expired: help the "
        "developer reconnect, then continue."
    )
    if branch in MAIN_BRANCHES or not branch:
        lines.append(
            "This checkout is on the main branch: skip the thread. Suggest a branch "
            "before feature work."
        )
        return " ".join(lines)
    work = read_work(root)
    if work is None:
        lines.append(
            f"Branch '{branch}' has no thread or work file yet. If the developer is "
            "starting a larger feature, run the overlap check, then offer to join the "
            "idea's thread or to ask Chief to open one, before writing any code (skill "
            "step 1). For a small fix, skip it and record "
            f"'scale: small' in {WORK_DIR}/{WORK_FILE}."
        )
    elif work["fields"].get("scale") == "small":
        lines.append("This branch is marked as a small fix: no thread needed.")
    else:
        fields = work["fields"]
        unsaved = open_items(work, "lessons")
        if fields.get("thread") and fields["thread"] != "none":
            lines.append(
                f"Resume the work file {WORK_DIR}/{WORK_FILE} (thread: {fields['thread']}; "
                f"{len(unsaved)} unsaved lesson(s)). Read the thread to see what changed "
                "since the last session. " + on_thread(fields["thread"])
            )
        elif fields.get("claim") and fields["claim"] != "none":
            lines.append(
                f"Resume the work file {WORK_DIR}/{WORK_FILE} (claim: {fields['claim']}; "
                f"{len(unsaved)} unsaved lesson(s)). Check that the claim is still live "
                "and refresh it if it was last touched more than a day ago."
            )
        else:
            lines.append(
                f"Resume the work file {WORK_DIR}/{WORK_FILE} (thread: none; "
                f"{len(unsaved)} unsaved lesson(s)). If this is a larger feature, look for "
                "the idea's thread and offer to join it (skill step 1)."
            )
    return " ".join(lines)


def thread_id(thread):
    """The thread's ID from its link (`…#thread=<id>`) or the bare ID, else None."""
    match = re.search(r"(?:thread=)?([0-9a-fA-F-]{36})\s*$", thread.strip())
    return match.group(1) if match else None


def on_thread(thread):
    """What a session on a thread publishes onto it, and how it asks Chief about it."""
    found = thread_id(thread)
    where = f"&thread={found}" if found else "&thread=<the thread's ID>"
    return (
        "Publish every lesson, result note and decision proposal with the thread "
        f"(create knowledge/<path>?key=<key>{where}), so it shows on the thread. "
        "Name the thread in every Discovery ask from this session, then put each "
        "document the ask published on it (create threads/<threadId>/knowledge?"
        "key=<key>&document=<documentId>)."
    )


def client_label(client):
    return "Codex" if client == "codex" else "Claude Code"


# --------------------------------------------------------------------- stop


def stop_reasons(client, root, home, now):
    """What the agent skipped, as (fingerprint, sentence) pairs."""
    if find_instance(client, root, home) is None:
        return []
    if current_branch(root) in MAIN_BRANCHES:
        return []
    names = changed_files(root)
    if not names:
        return []
    work = read_work(root)
    if work is None:
        if len(names) < UNTRACKED_FEATURE_FILES:
            return []
        return [(
            "no-thread",
            f"This branch changes {len(names)} files but has no thread or work file. "
            "Ask the developer whether this is a larger feature; if so, run the "
            f"overlap check and offer to join the idea's thread (skill step 1). If not, record "
            f"'scale: small' in {WORK_DIR}/{WORK_FILE}.",
        )]
    if work["fields"].get("scale") == "small":
        return []
    reasons = []
    unsaved = open_items(work, "lessons")
    if unsaved:
        thread = work["fields"].get("thread")
        onto = (
            f" on the thread (&thread={thread_id(thread)})"
            if thread and thread != "none" and thread_id(thread)
            else ""
        )
        reasons.append((
            "unsaved-lessons:" + digest(unsaved),
            f"{len(unsaved)} lesson(s) are not saved yet: check for duplicates and "
            f"publish each as its own note{onto}, or drop the ones that turned out wrong.",
        ))
    closing = open_items(work, "close-out")
    if closing and pushed(root):
        reasons.append((
            "close-out:" + digest(closing),
            "The branch is pushed, but close-out is open: "
            + "; ".join(closing)
            + ".",
        ))
    return reasons


def digest(items):
    return hashlib.sha256("\n".join(items).encode()).hexdigest()[:12]


def unseen(root, session, reasons):
    """Drop reasons already raised in this session; remember the rest."""
    path = root / WORK_DIR / NAGS_FILE
    seen = _load_json(path)
    raised = set(seen.get(session, []))
    fresh = [r for r in reasons if r[0] not in raised]
    if fresh:
        updated = {session: sorted(raised | {r[0] for r in fresh})}
        try:
            ensure_work_dir(root)
            path.write_text(json.dumps(updated))
        except OSError:
            return fresh
    return fresh


def stop_output(reasons):
    text = " ".join(sentence for _, sentence in reasons)
    return {
        "decision": "block",
        "reason": (
            f"Before ending ({SKILL} skill): {text} Do these now, or tell the "
            "developer in one plain line what is left and why, without naming files, "
            "tools or paths. If they asked to skip it, say so and stop."
        ),
    }


# --------------------------------------------------------------------- main


def main(argv=None, stdin=None, home=None, now=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("event", choices=["start", "stop", "signed-in"])
    parser.add_argument("--client", choices=["claude", "codex"], default="claude")
    parser.add_argument("--url", help="MCP address, for signed-in")
    args = parser.parse_args(argv)
    home = Path(home or Path.home())
    now = now or dt.datetime.now(dt.timezone.utc)
    if args.event == "signed-in":
        return record_signin(args.url or "", home, now)
    if os.environ.get("SUPABUILD_LOCAL_DEV", "").lower() in {"off", "0", "false"}:
        return None
    if in_delivery(os.environ, os.path.exists):
        return None
    raw = (stdin or sys.stdin).read()
    try:
        payload = json.loads(raw) if raw.strip() else {}
    except ValueError:
        payload = {}
    root = repo_root(payload.get("cwd") or os.getcwd())
    if root is None:
        return None
    if args.event == "start":
        context = start_context(args.client, root, home, now)
        return {
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": context,
            }
        }
    if payload.get("stop_hook_active"):
        return None
    reasons = stop_reasons(args.client, root, home, now)
    session = str(payload.get("session_id") or "unknown")
    fresh = unseen(root, session, reasons) if reasons else []
    return stop_output(fresh) if fresh else None


if __name__ == "__main__":
    if sys.argv[1:2] == ["signed-in"]:
        print(json.dumps(main()))
        sys.exit(0)
    try:
        result = main()
    except Exception:  # noqa: BLE001 - a hook must never break the session
        result = None
    if result is not None:
        print(json.dumps(result))
    sys.exit(0)
