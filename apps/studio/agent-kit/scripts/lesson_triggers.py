"""Sub-5 ms local lesson trigger matcher for agent-kit session hooks (decision 7fa5b838).

Caches the project's compact revision-keyed `lesson-index.json` under `.hamster-oss/` when
the session calls `read knowledge/lesson-index` over MCP (zero auth tokens in hooks, zero
Studio calls on the tool hot path), matches concrete runtime signals (failing shell commands,
entering a new code area, pre-commit touched areas), enforces strict per-event and per-session
context budgets, and tracks post-trigger command recoveries.

Standard library only, Python 3.9 or newer.
"""

import json
import os
import re
import subprocess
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
    }


def _extract_mcp_json(reply):
    """Unwraps an MCP tool_response (plain JSON, string, or content-block list) to a dict."""
    if isinstance(reply, dict):
        if "lessons" in reply and isinstance(reply["lessons"], list):
            return reply
        for key in ("content", "result", "output"):
            if key in reply:
                found = _extract_mcp_json(reply[key])
                if found is not None:
                    return found
        return None
    if isinstance(reply, list):
        for item in reply:
            if isinstance(item, dict) and isinstance(item.get("text"), str):
                found = _extract_mcp_json(item["text"])
                if found is not None:
                    return found
            else:
                found = _extract_mcp_json(item)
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
        return _extract_mcp_json(parsed)
    return None


def cache_index_from_tool(root, payload):
    """If `payload` is a `read knowledge/lesson-index` MCP response, caches it locally."""
    call = payload.get("toolCall")
    if isinstance(call, dict):  # Antigravity
        name = str(call.get("name") or "")
        given = call.get("args") if isinstance(call.get("args"), dict) else {}
        if name == "call_mcp_tool":
            name = str(given.get("ToolName") or "")
            given = given.get("Arguments") if isinstance(given.get("Arguments"), dict) else {}
        reply = payload.get("tool_response")
    else:
        name = str(payload.get("tool_name") or "")
        given = payload.get("tool_input") if isinstance(payload.get("tool_input"), dict) else {}
        reply = payload.get("tool_response")
    path = given.get("path")
    if not isinstance(path, str) or not re.search(r"(?:^|__|[./:])read$", name):
        return False
    route = path.lstrip("/").split("?", 1)[0]
    if route != "knowledge/lesson-index":
        return False
    data = _extract_mcp_json(reply)
    if not isinstance(data, dict) or not isinstance(data.get("lessons"), list):
        return False
    _write_json(_work_dir(root) / INDEX_FILE, data)
    return True


def _load_index(root):
    data = _load_json(_work_dir(root) / INDEX_FILE)
    if isinstance(data, dict) and isinstance(data.get("lessons"), list):
        return data["lessons"]
    return None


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


def _select_and_record(state, via, candidates):
    blocks = []
    for _, entry, signal in candidates:
        if len(blocks) >= MAX_PER_TRIGGER or len(state["injectedIds"]) >= MAX_SESSION_LESSONS:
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
        block = (
            f"[Lesson {short_id} · matched {signal}] {title}\n{fix}\n"
            f"(Full lesson: read knowledge/{doc_path}. If applied, add `{short_id}` to `Lessons applied:`.)"
        )
        state["injectedIds"].append(doc_id)
        state["totalChars"] += len(block)
        state["events"].append({
            "lessonId": doc_id,
            "via": via,
            "signal": signal,
            "chars": len(block),
        })
        blocks.append(block)
    return "\n\n".join(blocks) if blocks else None


def match_edit(root, edited_paths):
    """Matches newly entered code areas against cached `lesson-index.json` (<= 2 lessons)."""
    if not edited_paths:
        return None
    lessons = _load_index(root)
    if not lessons:
        return None
    state = _load_state(root)
    if (len(state["injectedIds"]) >= MAX_SESSION_LESSONS
            or state["totalChars"] >= MAX_SESSION_CHARS):
        return None
    seen_areas = set(state["seenAreas"])
    new_pairs = []
    for raw in edited_paths:
        rel = _rel_path(root, raw)
        area = _area_of(rel)
        if area and area not in seen_areas:
            seen_areas.add(area)
            state["seenAreas"].append(area)
            new_pairs.append((rel, area))
    if not new_pairs:
        return None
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
    text = _select_and_record(state, "trigger:path", candidates)
    _save_state(root, state)
    return text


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
    if payload.get("is_error") is True:
        return True
    if isinstance(payload.get("error"), str) and payload["error"].strip():
        return True
    resp = payload.get("tool_response")
    if isinstance(resp, dict) and resp.get("is_error") is True:
        return True
    lower = response_text.lower()
    return any(marker in lower for marker in FAILURE_MARKERS)


def match_command(root, payload):
    """Matches a failing shell command against cached `lesson-index.json` (<= 2 lessons)
    and tracks post-trigger command recoveries when a retried command passes."""
    call = payload.get("toolCall")
    if isinstance(call, dict):
        given = call.get("args") if isinstance(call.get("args"), dict) else {}
        reply = payload.get("tool_response")
    else:
        given = payload.get("tool_input") if isinstance(payload.get("tool_input"), dict) else {}
        reply = payload.get("tool_response")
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
    if not failed:
        # Fast path: only read state if a pending recovery might exist.
        state_path = _work_dir(root) / STATE_FILE
        if not state_path.exists():
            return None
        state = _load_state(root)
        if key in state["pendingCommands"]:
            state["pendingCommands"].pop(key, None)
            state["recoveries"] += 1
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
    before = len(state["injectedIds"])
    text = _select_and_record(state, "trigger:error", candidates)
    if len(state["injectedIds"]) > before:
        state["pendingCommands"][key] = {
            "lessonIds": state["injectedIds"][before:],
            "runsLeft": 2,
        }
    _save_state(root, state)
    return text


def match_commit(root):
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
        notes.append(
            f"If any injected lesson helped this change, end the change description with "
            f"`Lessons applied: <short ids>` (injected this session: {shorts})."
        )
    return "\n\n".join(notes) if notes else None
