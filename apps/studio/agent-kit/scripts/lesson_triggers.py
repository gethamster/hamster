"""Sub-5 ms local lesson trigger matcher for agent-kit session hooks (decision 7fa5b838).

Keeps the project's compact revision-keyed `lesson-index.json` under `.hamster-oss/`: the
session-start hook fetches it itself (`refresh_index`, `GET <origin>/agent-kit/lesson-index`
with the member's Git connection token, at most once every `INDEX_REFRESH_MINUTES`, a
revision-keyed answer that is tiny when nothing changed, a short timeout, and never blocking
the session), and a session that reads `knowledge/lesson-index` over MCP caches that too.
No Studio call happens on the tool hot path. It matches concrete runtime signals (failing
shell commands, entering a new code area, pre-commit touched areas), enforces strict
per-event and per-session context budgets, tracks post-trigger command recoveries, and
writes one line per index refresh and per fired trigger to `.hamster-oss/lessons.log`
(time, kind, lesson ids; never a token or command output).

Standard library only, Python 3.9 or newer.
"""

import base64
import datetime as dt
import json
import os
import re
import subprocess
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

INDEX_FILE = "lesson-index.json"
STATE_FILE = "lessons-injected.json"
# Present while a command that triggered a lesson awaits its retry; the shell pre-filter in
# the PostToolUse hooks checks it so a passing retry still reaches `match_command`.
PENDING_MARKER = "lessons-pending"
MAX_PER_TRIGGER = 2
MAX_CHARS_PER_LESSON = 800
MAX_SESSION_LESSONS = 8
MAX_SESSION_CHARS = 6400
LOG_FILE = "lessons.log"
LOG_LINES = 200
# The session-start refresh asks Studio at most this often per checkout (a resume, /clear or
# compaction starts a session too), and waits at most INDEX_TIMEOUT seconds for it.
INDEX_REFRESH_MINUTES = 10
INDEX_TIMEOUT = 2
INDEX_ROUTE = "/agent-kit/lesson-index"
ATTEMPT_FILE = "lesson-index-attempt.json"

FAILURE_MARKERS = (
    "exit code ",
    "exited with code",
    "command exited with",
    "error:",
    "error[e",
    "failed",
    "panicked at",
    "fatal:",
    "permission denied",
    "database is locked",
    "timed out",
    "connection refused",
    "cannot find",
    "not found",
    "conflict",
    "forbidden",
)

# A failing command piped into another (`cargo test | tail -20`) exits with the last command's
# status, so the client reports a pass. Only these lines, which a failing tool prints and a
# passing run does not, mark such a pipeline as failed; "0 failed" or "not found" do not.
# `cargo test | head` can stop before its summary, so a `test <name> ... FAILED` line counts.
PIPED_FAILURE_LINE = re.compile(
    r"^\s*(?:error(?:\[[a-z0-9]+\])?:|fatal:|npm err!|traceback \(most recent call last\))"
    r"|panicked at|^test result: failed|^(?-i:FAILED)\b|(?-i: \.\.\. FAILED)\s*$"
    r"|\bexit (?:code|status):? [1-9]",
    re.IGNORECASE | re.MULTILINE,
)


def _work_dir(root):
    preferred = Path(root) / ".hamster-oss"
    if preferred.is_dir():
        return preferred
    old = Path(root) / ".supabuild"
    return old if old.is_dir() else preferred


def _load_json(path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def _write_json(path, data):
    path = Path(path)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        ignore = path.parent / ".gitignore"
        if not ignore.exists():
            ignore.write_text("*\n", encoding="utf-8")
        tmp = path.with_suffix(path.suffix + ".tmp")
        tmp.write_text(json.dumps(data), encoding="utf-8")
        os.replace(tmp, path)
    except OSError:
        pass


def _save_state(root, state):
    """Saves session state and keeps the pending-recovery marker in step with it."""
    folder = _work_dir(root)
    _write_json(folder / STATE_FILE, state)
    marker = folder / PENDING_MARKER
    try:
        if state["pendingCommands"]:
            marker.touch()
        elif marker.exists():
            marker.unlink()
    except OSError:
        pass


def _load_state(root):
    raw = _load_json(_work_dir(root) / STATE_FILE)
    if not isinstance(raw, dict):
        raw = {}
    return {
        "injectedIds": list(raw.get("injectedIds") or []),
        "totalChars": int(raw.get("totalChars") or 0),
        "seenAreas": list(raw.get("seenAreas") or []),
        "events": list(raw.get("events") or []),
        "pendingCommands": dict(raw.get("pendingCommands") or {}),
        "recoveries": int(raw.get("recoveries") or 0),
        "recoveredEvents": list(raw.get("recoveredEvents") or []),
    }


def _antigravity_reply(payload):
    """An Antigravity tool's output: `result` (`tool_response` in older payloads)."""
    reply = payload.get("tool_response")
    return payload.get("result") if reply is None else reply


def _extract_tool_call(payload):
    """Returns `(name, given_args, reply)` across Claude, Codex, Antigravity, and Capy."""
    call = payload.get("toolCall")
    if isinstance(call, dict):  # Antigravity
        name = str(call.get("name") or "")
        given = call.get("args") if isinstance(call.get("args"), dict) else {}
        if name == "call_mcp_tool":
            name = str(given.get("ToolName") or "")
            given = given.get("Arguments") if isinstance(given.get("Arguments"), dict) else {}
        reply = _antigravity_reply(payload)
        if reply is None and payload.get("error"):
            reply = payload["error"]
        return name, given, reply
    if "tool" in payload and "tool_name" not in payload:  # Capy
        name = str(payload.get("tool") or "")
        given = payload.get("input") if isinstance(payload.get("input"), dict) else {}
        reply = payload.get("summary")
        return name, given, reply
    name = str(payload.get("tool_name") or "")
    given = payload.get("tool_input") if isinstance(payload.get("tool_input"), dict) else {}
    reply = payload.get("tool_response")
    return name, given, reply


def _unwrap_json(reply):
    """Unwraps an MCP tool_response (plain JSON, string, or content-block list) to a dict."""
    if isinstance(reply, dict):
        for key in ("content", "result", "output"):
            if key in reply and not ("lessons" in reply or "guidance" in reply or "revision" in reply):
                found = _unwrap_json(reply[key])
                if found is not None:
                    return found
        return reply
    if isinstance(reply, list):
        for item in reply:
            if isinstance(item, dict) and isinstance(item.get("text"), str):
                found = _unwrap_json(item["text"])
                if found is not None:
                    return found
            else:
                found = _unwrap_json(item)
                if found is not None:
                    return found
        return None
    if isinstance(reply, str):
        text = reply.strip()
        if not text:
            return None
        try:
            parsed = json.loads(text)
        except ValueError:
            return None
        return _unwrap_json(parsed)
    return None


def _extract_mcp_json(reply):
    """Unwraps an MCP `lesson-index` tool_response to a dict holding `lessons`."""
    data = _unwrap_json(reply)
    if isinstance(data, dict) and isinstance(data.get("lessons"), list):
        return data
    return None


def cache_index_from_tool(root, payload):
    """If `payload` is a `read knowledge/lesson-index` MCP response, caches it locally."""
    name, given, reply = _extract_tool_call(payload)
    path = given.get("path")
    if not isinstance(path, str) or not re.search(r"(?:^|__|[./:])read$", name):
        return False
    route = path.lstrip("/").split("?", 1)[0]
    if route != "knowledge/lesson-index":
        return False
    data = _extract_mcp_json(reply)
    if not isinstance(data, dict) or not isinstance(data.get("lessons"), list):
        return False
    _write_json(_work_dir(root) / INDEX_FILE, {
        **data, "source": "mcp", "checkedAt": _now().isoformat(timespec="seconds")})
    log_event(root, {"event": "index", "via": "mcp-read", "outcome": "cached",
                     "revision": data.get("revision"), "count": len(data["lessons"])})
    return True


def stale_index_nudge(root, payload):
    """When `read threads/<id>/guidance` reports a newer `lessonIndexRevision` than the local
    cache (or the cache is absent), returns a short one-line refresh nudge."""
    name, given, reply = _extract_tool_call(payload)
    path = given.get("path")
    if not isinstance(path, str) or not re.search(r"(?:^|__|[./:])read$", name):
        return None
    route = path.lstrip("/").split("?", 1)[0]
    if not re.fullmatch(r"threads/[^/]+/guidance", route):
        return None
    data = _unwrap_json(reply)
    if not isinstance(data, dict):
        return None
    guidance = data.get("guidance") if isinstance(data.get("guidance"), dict) else data
    wanted = guidance.get("lessonIndexRevision") or guidance.get("revision")
    if not isinstance(wanted, str) or not wanted.strip():
        return None
    cached = _load_json(_work_dir(root) / INDEX_FILE)
    current = cached.get("revision") if isinstance(cached, dict) else None
    if current == wanted:
        return None
    return (
        "Your local lesson trigger index is missing or behind this revision. "
        "Call read knowledge/lesson-index once so hooks can match lessons just in time."
    )


def _load_index(root):
    data = _load_json(_work_dir(root) / INDEX_FILE)
    if isinstance(data, dict) and isinstance(data.get("lessons"), list):
        return data["lessons"]
    return None


def _now():
    return dt.datetime.now(dt.timezone.utc)


def log_event(root, event, now=None):
    """Appends one JSON line to `.hamster-oss/lessons.log`, keeping the last LOG_LINES."""
    stamp = (now or _now()).isoformat(timespec="seconds")
    line = json.dumps({"at": stamp, **event}, sort_keys=True)
    path = _work_dir(root) / LOG_FILE
    try:
        old = path.read_text(encoding="utf-8").splitlines() if path.exists() else []
    except OSError:
        old = []
    lines = (old + [line])[-LOG_LINES:]
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        ignore = path.parent / ".gitignore"
        if not ignore.exists():
            ignore.write_text("*\n", encoding="utf-8")
        tmp = path.with_suffix(".tmp")
        tmp.write_text("\n".join(lines) + "\n", encoding="utf-8")
        os.replace(tmp, path)
    except OSError:
        pass


def _recent(stamp, now, minutes):
    if not isinstance(stamp, str):
        return False
    try:
        at = dt.datetime.fromisoformat(stamp)
    except ValueError:
        return False
    if at.tzinfo is None:
        at = at.replace(tzinfo=dt.timezone.utc)
    age = ((now or _now()) - at).total_seconds()
    return 0 <= age < minutes * 60


def index_fresh(root, now=None, minutes=INDEX_REFRESH_MINUTES):
    """Whether the index was fetched, confirmed or last asked for in the last `minutes`, so a
    failing instance (offline, or one without the route) is not asked at every session start."""
    folder = _work_dir(root)
    data = _load_json(folder / INDEX_FILE)
    attempt = _load_json(folder / ATTEMPT_FILE)
    return (_recent(data.get("checkedAt") if isinstance(data, dict) else None, now, minutes)
            or _recent(attempt.get("at") if isinstance(attempt, dict) else None, now, minutes))


def _basic(token):
    return "Basic " + base64.b64encode(f"hamster-oss:{token}".encode()).decode()


def refresh_index(root, origin, repository, token, now=None, opener=urllib.request.urlopen,
                  timeout=INDEX_TIMEOUT):
    """Fetches the lesson index for `repository` from the instance at `origin` with the
    member's Git connection token and caches it, sending the cached revision so an unchanged
    index costs a tiny answer. Never raises; returns what happened, for the log."""
    now = now or _now()
    path = _work_dir(root) / INDEX_FILE
    _write_json(_work_dir(root) / ATTEMPT_FILE, {"at": now.isoformat(timespec="seconds")})
    cached = _load_json(path)
    cached = cached if isinstance(cached, dict) and isinstance(cached.get("lessons"), list) else None
    query = {"repository": repository}
    if cached and cached.get("revision"):
        query["revision"] = str(cached["revision"])
    url = f"{origin.rstrip('/')}{INDEX_ROUTE}?{urllib.parse.urlencode(query)}"
    request = urllib.request.Request(url, headers={
        "Authorization": _basic(token), "Accept": "application/json",
        "User-Agent": "hamster-oss-agent-kit"})
    result = {"event": "index", "via": "session-start", "repository": repository}
    try:
        with opener(request, timeout=timeout) as reply:
            data = json.loads(reply.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        log_event(root, {**result, "outcome": "refused", "status": error.code}, now)
        return "refused"
    except Exception:  # noqa: BLE001 - a session start never waits on or fails for this
        log_event(root, {**result, "outcome": "unreachable"}, now)
        return "unreachable"
    if not isinstance(data, dict):
        log_event(root, {**result, "outcome": "unreadable"}, now)
        return "unreadable"
    stamp = now.isoformat(timespec="seconds")
    if data.get("unchanged") and cached and str(data.get("revision")) == str(cached.get("revision")):
        _write_json(path, {**cached, "checkedAt": stamp})
        log_event(root, {**result, "outcome": "unchanged", "revision": data.get("revision"),
                         "count": len(cached["lessons"])}, now)
        return "unchanged"
    if not isinstance(data.get("lessons"), list):
        log_event(root, {**result, "outcome": "unreadable"}, now)
        return "unreadable"
    _write_json(path, {"revision": data.get("revision"), "count": len(data["lessons"]),
                       "lessons": data["lessons"], "source": "kit", "checkedAt": stamp})
    log_event(root, {**result, "outcome": "cached", "revision": data.get("revision"),
                     "count": len(data["lessons"])}, now)
    return "cached"


def _log_fired(root, state, before, kind):
    """Logs the lessons a trigger just injected (ids, kind, signal), if any."""
    fired = state["events"][before:]
    if fired:
        log_event(root, {"event": "fired", "kind": kind,
                         "lessonIds": [e["lessonId"] for e in fired],
                         "signals": [e["signal"] for e in fired]})


def _rel_path(root, raw_path):
    text = str(raw_path or "").strip().replace("\\", "/")
    if not text:
        return ""
    try:
        resolved = Path(text).resolve()
        rel = resolved.relative_to(Path(root).resolve())
        return rel.as_posix()
    except (OSError, ValueError):
        return text.lstrip("./").lstrip("/")


def _area_of(rel):
    parts = [p for p in rel.split("/") if p]
    return "/".join(parts[:-1]) if len(parts) >= 2 else ""


def _tokens(text):
    return {t.lower() for t in re.findall(r"[A-Za-z0-9]+", str(text or "")) if len(t) >= 4}


def _select_and_record(state, via, candidates, *, limit=MAX_PER_TRIGGER, chars=None, prefix=""):
    blocks = []
    for _, entry, signal in candidates:
        if len(blocks) >= limit or len(state["injectedIds"]) >= MAX_SESSION_LESSONS:
            break
        remaining = MAX_SESSION_CHARS - state["totalChars"]
        if remaining < 120:
            break
        fix_limit = min(MAX_CHARS_PER_LESSON, remaining - 100)
        fix = str(entry.get("fix") or "").strip()[:fix_limit]
        short_id = str(entry.get("shortId") or str(entry.get("id") or "")[:8])
        title = str(entry.get("title") or "Lesson")
        doc_path = str(entry.get("path") or "")
        doc_id = str(entry.get("id") or short_id)
        heading = f"{prefix}[Lesson {short_id} · matched {signal}] {title}\n"
        footer = f"\n(Full lesson: read knowledge/{doc_path}. If applied, add `{short_id}` to `Lessons applied:`.)"
        if chars is not None:
            available = chars - (2 if blocks else 0) - len(heading) - len(footer)
            if available < 0:
                continue
            fix = fix[:available]
            chars = available - len(fix)
        block = heading + fix + footer
        state["injectedIds"].append(doc_id)
        state["totalChars"] += len(block)
        state["events"].append({
            "lessonId": doc_id,
            "via": via,
            "signal": signal,
            "chars": len(block),
            "path": doc_path,
            "title": title,
        })
        blocks.append(block)
    return blocks


def match_edit(root, edited_paths):
    return "\n\n".join(match_edit_blocks(root, edited_paths)) or None


def match_edit_blocks(root, edited_paths, *, limit=MAX_PER_TRIGGER, chars=None, prefix=""):
    """Matches newly entered code areas against cached `lesson-index.json` (<= 2 lessons)."""
    if not edited_paths:
        return []
    lessons = _load_index(root)
    if not lessons:
        return []
    state = _load_state(root)
    if (len(state["injectedIds"]) >= MAX_SESSION_LESSONS
            or state["totalChars"] >= MAX_SESSION_CHARS):
        return []
    seen_areas = set(state["seenAreas"])
    new_pairs = []
    for raw in edited_paths:
        rel = _rel_path(root, raw)
        area = _area_of(rel)
        if area and area not in seen_areas:
            seen_areas.add(area)
            new_pairs.append((rel, area))
    if not new_pairs:
        return []
    injected = set(state["injectedIds"])
    candidates = []
    for entry in lessons:
        if str(entry.get("id") or "") in injected:
            continue
        best = ""
        for pat in entry.get("paths") or []:
            clean = str(pat).strip("/").removesuffix("/**")
            if not clean:
                continue
            for rel, area in new_pairs:
                if (rel == clean or rel.startswith(clean + "/")
                        or area == clean or area.startswith(clean + "/")):
                    if len(clean) > len(best):
                        best = clean
        if best:
            candidates.append((len(best), entry, f"code area `{best}`"))
    candidates.sort(key=lambda item: item[0], reverse=True)
    before = len(state["events"])
    blocks = _select_and_record(state, "trigger:path", candidates, limit=limit,
                                chars=chars, prefix=prefix)
    if chars is None or len(blocks) == len(candidates):
        state["seenAreas"].extend(area for _, area in new_pairs)
    _save_state(root, state)
    _log_fired(root, state, before, "path")
    return blocks


def _command_key(command):
    return " ".join(str(command or "").split()[:3]).lower()


def _output_failed(payload, response_text):
    event = payload.get("hook_event_name")
    if event == "PostToolUseFailure":
        return True
    resp = payload.get("tool_response")
    if event == "PostToolUse" and isinstance(resp, dict) and "stdout" in resp:
        # Claude Code sends a failing command to PostToolUseFailure, so this one passed even
        # when its output says "0 failed" or "error:".
        return False
    for key in ("exit_code", "exitCode"):
        val = payload.get(key)
        if isinstance(val, int) and val != 0:
            return True
        resp = payload.get("tool_response")
        if isinstance(resp, dict) and isinstance(resp.get(key), int) and resp[key] != 0:
            return True
    if payload.get("is_error") is True or payload.get("isError") is True:
        return True
    if isinstance(payload.get("error"), str) and payload["error"].strip():
        return True
    resp = payload.get("tool_response")
    if isinstance(resp, dict) and resp.get("is_error") is True:
        return True
    lower = response_text.lower()
    # Antigravity's run_command result starts with this header; elsewhere the words may be
    # any line of a command's own output, so only the header counts as the exit code.
    exited = re.match(r"\s*command exited with code (-?\d+)", lower)
    if exited:
        return int(exited.group(1)) != 0
    return any(marker in lower for marker in FAILURE_MARKERS)


def _pipeline_head(command):
    """The command that feeds the first pipe (`|` or `|&`, not `||`, not quoted): the part
    after the last `&&`, `||`, `;` or newline before it, so `cd x && cargo test | tail` gives
    `cargo test` and `cargo test && cat old.log | tail` gives `cat old.log`. None without a
    pipe."""
    quote = ""
    start = 0
    i = 0
    while i < len(command):
        ch = command[i]
        if quote:
            if ch == "\\" and quote == '"':
                i += 1
            elif ch == quote:
                quote = ""
        elif ch == "\\":
            i += 1
        elif ch in "'\"":
            quote = ch
        elif command[i:i + 2] in ("&&", "||"):
            start = i + 2
            i += 2
            continue
        elif ch in ";\n":
            start = i + 1
        elif ch == "|":
            return command[start:i].strip() or None
        i += 1
    return None


def _pipe_masked_head(command, response_text):
    """When a passing pipeline's output still shows a failure line, returns the pipeline's
    first part: the command that failed, whose lessons may fire."""
    head = _pipeline_head(command)
    if head and PIPED_FAILURE_LINE.search(_plain_text(response_text)):
        return head
    return None


def _plain_text(reply):
    """A tool reply's own text, its lines intact: a dict's or list's strings joined (Claude
    sends `{"stdout": ..., "stderr": ...}`), so line-start patterns see real lines."""
    if isinstance(reply, str):
        try:
            parsed = json.loads(reply)
        except ValueError:
            return reply
        return reply if isinstance(parsed, str) else _plain_text(parsed)
    if isinstance(reply, dict):
        return "\n".join(_plain_text(v) for v in reply.values())
    if isinstance(reply, list):
        return "\n".join(_plain_text(v) for v in reply)
    return reply if isinstance(reply, str) else ""


def match_command(root, payload):
    """Matches a failing shell command against cached `lesson-index.json` (<= 2 lessons),
    including one whose failure a pipe hid, and tracks post-trigger command recoveries when
    a retried command passes."""
    _, given, reply = _extract_tool_call(payload)
    if reply is None and isinstance(payload.get("error"), str):
        # Claude Code's PostToolUseFailure carries the output as `error`.
        reply = payload["error"]
    command = given.get("command") or given.get("cmd") or given.get("CommandLine") or ""
    if isinstance(command, list):
        command = " ".join(str(p) for p in command)
    command = str(command).strip()
    if not command:
        return None
    response_text = reply if isinstance(reply, str) else json.dumps(reply, default=str)
    key = _command_key(command)
    failed = _output_failed(payload, response_text)
    # A pipe hides a failure's exit code: such a failure matches only the lessons for the
    # pipeline's own first command, so a passing pipeline's output never fires another's.
    masked_head = None if failed else _pipe_masked_head(command, response_text)
    if not failed and not masked_head:
        # Fast path: only read state if a pending recovery might exist.
        state_path = _work_dir(root) / STATE_FILE
        if not state_path.exists():
            return None
        state = _load_state(root)
        # A retry often chains the lesson's fix first (`make widget-cache && make widgets`):
        # each passing part of a chain counts as that command passing.
        passed = [key] + [_command_key(part) for part in re.split(r"&&|;|\n", command)]
        recovered = [k for k in dict.fromkeys(passed) if k in state["pendingCommands"]]
        for done in recovered:
            pending = state["pendingCommands"].pop(done, None) or {}
            state["recoveries"] += 1
            lessons_meta = pending.get("lessons") or [
                {"lessonId": lid, "path": "", "title": ""}
                for lid in (pending.get("lessonIds") or [])
            ]
            state["recoveredEvents"].extend(lessons_meta)
        if recovered:
            _save_state(root, state)
        return None
    lessons = _load_index(root)
    if not lessons:
        return None
    state = _load_state(root)
    if key in state["pendingCommands"]:
        left = int(state["pendingCommands"][key].get("runsLeft") or 1)
        if left <= 1:
            state["pendingCommands"].pop(key, None)
        else:
            state["pendingCommands"][key]["runsLeft"] = left - 1
    if (len(state["injectedIds"]) >= MAX_SESSION_LESSONS
            or state["totalChars"] >= MAX_SESSION_CHARS):
        _save_state(root, state)
        return None
    lower_out = response_text.lower()
    lower_cmd = command.lower()
    out_tokens = _tokens(response_text)
    injected = set(state["injectedIds"])
    candidates = []
    for entry in lessons:
        if str(entry.get("id") or "") in injected:
            continue
        if masked_head and not any(
                str(cmd) and str(cmd).lower() in masked_head.lower()
                for cmd in entry.get("commands") or []):
            continue
        matched_err = ""
        for sig in entry.get("errors") or []:
            sig = str(sig)
            if len(sig) >= 6 and sig.lower() in lower_out and len(sig) > len(matched_err):
                matched_err = sig
        if matched_err:
            candidates.append((100 + len(matched_err), entry, f'error "{matched_err}"'))
            continue
        for cmd in entry.get("commands") or []:
            cmd = str(cmd)
            if cmd and cmd.lower() in lower_cmd:
                lesson_tokens = _tokens(f"{entry.get('title', '')} {entry.get('fix', '')}")
                overlap = len(out_tokens & lesson_tokens)
                if overlap >= 2:
                    candidates.append((20 + overlap * 5, entry, f"command `{cmd}`"))
                    break
    candidates.sort(key=lambda item: item[0], reverse=True)
    before_events = len(state["events"])
    text = "\n\n".join(_select_and_record(state, "trigger:error", candidates)) or None
    if len(state["events"]) > before_events:
        added = state["events"][before_events:]
        state["pendingCommands"][key] = {
            "lessonIds": [e["lessonId"] for e in added],
            "lessons": [
                {"lessonId": e["lessonId"], "path": e.get("path", ""), "title": e.get("title", "")}
                for e in added
            ],
            "runsLeft": 2,
        }
    _save_state(root, state)
    _log_fired(root, state, before_events, "error")
    return text


def match_commit(root, thread=None):
    """Checks files touched in HEAD for unseen area lessons and reminds about Lessons applied."""
    try:
        done = subprocess.run(
            ["git", "diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
            cwd=root, capture_output=True, text=True, timeout=5,
        )
        files = [line.strip() for line in (done.stdout or "").splitlines() if line.strip()]
    except (OSError, subprocess.SubprocessError):
        files = []
    notes = []
    area_hit = match_edit(root, files)
    if area_hit:
        notes.append(area_hit)
    state = _load_state(root)
    if state["injectedIds"]:
        shorts = " ".join(lid[:8] for lid in state["injectedIds"][:8])
        flush = ""
        if thread:
            flush = (
                f" Before raising the change, record the session's triggered lessons with "
                f"`create threads/{thread}/lesson-uses` using the JSON in `.hamster-oss/lessons-injected.json`."
            )
        notes.append(
            f"If any injected lesson helped this change, end the change description with "
            f"`Lessons applied: <short ids>` (injected this session: {shorts}).{flush}"
        )
    return "\n\n".join(notes) if notes else None
