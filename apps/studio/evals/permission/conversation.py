"""Record real Claude Code permission conversations with one pre-authorized MCP actor."""
from __future__ import annotations

import json
import os
import re
import shutil
import sys
import uuid
import subprocess
from pathlib import Path

ONBOARDING = Path(__file__).resolve().parents[4] / ".agents/skills/live-eval/onboarding"
sys.path.insert(0, str(ONBOARDING))
import onboarding_eval  # noqa: E402
import mcp_shim  # noqa: E402


def _private_json(path: Path, value: object) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as out:
        json.dump(value, out, indent=2)
        out.write("\n")


def _archive_persisted_outputs(turn: dict, capture_dir: Path, session_id: str) -> list[dict]:
    """Copy only Claude tool-result files referenced by this turn's real results."""
    sources = []
    projects = (Path(os.environ.get("CLAUDE_CONFIG_DIR", Path.home() / ".claude")) / "projects").resolve()
    for call in turn["calls"]:
        if call["server"] == "builtin":
            continue
        result = call.get("result", "")
        if not result.startswith("<persisted-output>\n"):
            continue
        match = re.search(r"Full output saved to: ([^\r\n]+)", result)
        if match is None:
            raise ValueError("Claude persisted-output marker has no saved file reference")
        source = Path(match.group(1)).resolve(strict=True)
        parts = source.relative_to(projects).parts
        if len(parts) != 4 or parts[1] != session_id or parts[2] != "tool-results":
            raise ValueError("Persisted output is outside this Claude session's tool-results directory")
        if source not in sources:
            sources.append(source)
    archived = []
    if sources:
        destination = capture_dir / "tool-results"
        destination.mkdir(mode=0o700)
        for index, source in enumerate(sources, 1):
            target = destination / f"{index:03d}-{source.name}"
            fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "wb") as out, source.open("rb") as original:
                shutil.copyfileobj(original, out)
            archived.append({"source": str(source), "archive": str(target)})
    return archived


class _ExactActorShim(mcp_shim.Shim):
    """Use the onboarding protocol handler without its connector or OAuth actions."""

    def tools(self, params: dict | None = None) -> dict:
        return self.connected().rpc("tools/list", params or {})

    def call(self, name: str, arguments: dict) -> dict:
        return self.connected().rpc("tools/call", {"name": name, "arguments": arguments})

    def connected(self) -> mcp_shim.Remote:
        if self.remote is None:
            entry = self.entry()
            self.remote = mcp_shim.Remote(entry["url"], entry["token"])
        return self.remote


def _stdio(state: Path, role: str) -> None:
    shim = _ExactActorShim(role, state)
    for line in sys.stdin:
        if line.strip():
            message = json.loads(line)
            reply = shim.handle(message)
            if message.get("method") == "initialize" and reply is not None:
                _private_json(state.parent / f"connector-initialize-{uuid.uuid4()}.json",
                              {"request": message, "response": reply})
            if reply is not None:
                sys.stdout.write(json.dumps(reply) + "\n")
                sys.stdout.flush()


def _metadata(turns: list[dict], requested: str | None) -> tuple[dict, dict]:
    versions, models, model_usage = [], [], []
    for turn in turns:
        for event in turn["events"]:
            if event.get("type") == "system" and event.get("subtype") == "init":
                version = event.get("claude_code_version")
                if version and version not in versions:
                    versions.append(version)
                model = event.get("model")
                if model and model not in models:
                    models.append(model)
            message = event.get("message")
            if isinstance(message, dict):
                model = message.get("model")
                if model and model not in models:
                    models.append(model)
            if event.get("modelUsage"):
                model_usage.append(event["modelUsage"])
                for model in event["modelUsage"]:
                    if model not in models:
                        models.append(model)
    return ({"name": "claude", "versions": versions},
            {"requested": requested, "observed": models, "modelUsage": model_usage})


def completion(turn: dict) -> dict:
    """Require both a clean process exit and a successful final client event."""
    exit_code = turn.get("exitCode")
    events = turn.get("events", [])
    # The result must end the turn; a client may append its own `system` notices after it
    # (Claude Code 2.1 adds `session_state_changed`), which say nothing about the turn.
    while events and events[-1].get("type") == "system":
        events = events[:-1]
    terminal = events[-1] if events and events[-1].get("type") == "result" else None
    return {"exitCode": exit_code, "terminalResult": terminal,
            "ok": type(exit_code) is int and exit_code == 0
            and terminal is not None and terminal.get("subtype") == "success"
            and terminal.get("is_error") is False and terminal.get("stop_reason") == "end_turn"}


class Conversation:
    """One persistent real-agent conversation, bound to one immutable actor."""

    def __init__(self, case_id: str, connection: dict, output_dir: Path,
                 model: str | None = None):
        role = connection["role"]
        if role not in ("instance", "account"):
            raise ValueError("connection role must be instance or account")
        if not connection.get("url") or not connection.get("token"):
            raise ValueError("connection requires the exact actor's MCP URL and token")
        self.case_id, self.model = case_id, model
        self.output_dir = Path(output_dir).resolve()
        self.output_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.output_dir.chmod(0o700)
        state = self.output_dir / "connection.json"
        _private_json(state, {role: {"url": connection["url"], "token": connection["token"]}})
        self.remote = mcp_shim.Remote(connection["url"], connection["token"])
        _private_json(self.output_dir / "initialization.json", self.remote.initialization)
        self.inventory = self.remote.rpc("tools/list", {})
        _private_json(self.output_dir / "inventory.json", self.inventory)
        self.agent = onboarding_eval.Agent(self.output_dir, state, model, read_outputs=True)
        server = "hamster-instance" if role == "instance" else "hamster"
        config = {"mcpServers": {server: {"command": sys.executable,
                  "args": ["-I", str(Path(__file__).resolve()), "--stdio", str(state), role]}}}
        self.agent.config.chmod(0o600)
        self.agent.config.write_text(json.dumps(config))
        self.agent.cwd.chmod(0o700)
        self.turns = []

    def turn(self, prompt: str) -> dict:
        index = len(self.turns) + 1
        output_dir, agent = self.output_dir, self.agent
        capture_dir = output_dir / f"turn-{index:03d}"
        capture_dir.mkdir(mode=0o700)
        _private_json(capture_dir / "prompt.json", {"prompt": prompt})
        try:
            try:
                turn = agent.turn(prompt, capture_dir=capture_dir)
            except (RuntimeError, subprocess.TimeoutExpired) as error:
                # Agent retains raw process evidence even when it cannot return a reply.
                stdout = (capture_dir / "stdout.jsonl").read_text()
                process = json.loads((capture_dir / "process.json").read_text())
                events, unparsed = [], []
                for line in stdout.splitlines():
                    try:
                        events.append(json.loads(line))
                    except json.JSONDecodeError:
                        unparsed.append(line)
                # A failed/partial client stream may still contain real product calls.
                calls, pending, replies, usage = [], {}, [], {}
                for event in events:
                    if event.get("type") == "result":
                        usage = onboarding_eval.usage_of(event)
                    message = event.get("message")
                    content = message.get("content", []) if isinstance(message, dict) else []
                    for part in content if isinstance(content, list) else []:
                        if part.get("type") == "tool_use":
                            name = part["name"]
                            pending[part["id"]] = {"tool": name.split("__")[-1],
                                "server": name.split("__")[1] if name.startswith("mcp__") else "builtin",
                                "input": part["input"]}
                        elif part.get("type") == "tool_result" and part.get("tool_use_id") in pending:
                            call = pending.pop(part["tool_use_id"])
                            body = part.get("content")
                            call.update(result=body if isinstance(body, str) else
                                        "".join(item.get("text", "") for item in body or []),
                                        isError=bool(part.get("is_error")))
                            calls.append(call)
                        elif part.get("type") == "text" and event.get("type") == "assistant":
                            replies.append(part["text"])
                turn = {"calls": calls + list(pending.values()), "text": replies[-1] if replies else "",
                        "replies": replies, "usage": usage, "events": events, "unparsedLines": unparsed,
                        "stdout": stdout, "stderr": (capture_dir / "stderr.txt").read_text(),
                        "exitCode": process["exitCode"], "clientError": str(error)}
            turn["completion"] = completion(turn)
            turn["persisted_outputs"] = _archive_persisted_outputs(turn, capture_dir, agent.session)
            self.turns.append(turn)
            _private_json(capture_dir / "turn.json", turn)
        finally:
            # Claude may create local session artifacts with its own default modes.
            for path in output_dir.rglob("*"):
                if not path.is_symlink():
                    path.chmod(0o700 if path.is_dir() else 0o600)
        return turn

    def finish(self) -> dict:
        turns = self.turns
        client, actual_model = _metadata(turns, self.model)
        usage = onboarding_eval.total_usage([turn["usage"] for turn in turns])
        # Tokens are per turn; resumed-session cost is cumulative.
        usage["cost_usd"] = turns[-1]["usage"].get("cost_usd", 0) if turns else 0
        result = {"case_id": self.case_id, "session_id": self.agent.session, "turns": turns,
                  "usage": usage,
                  "cost_basis": "Cumulative session API-price estimate from the last turn; not a subscription invoice",
                  "inventory": self.inventory, "client": client, "model": actual_model,
                  "initialization": self.remote.initialization}
        result["connector_initializations"] = [
            json.loads(path.read_text()) for path in sorted(self.output_dir.glob("connector-initialize-*.json"))]
        _private_json(self.output_dir / "conversation.json", result)
        return result


def converse(case_id: str, prompts: list[str], connection: dict, output_dir: Path,
             model: str | None = None) -> dict:
    """Capture consecutive turns of one real, exact-actor conversation."""
    conversation = Conversation(case_id, connection, output_dir, model)
    for prompt in prompts:
        conversation.turn(prompt)
    return conversation.finish()


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] != "--stdio":
        raise SystemExit("Only the private --stdio MCP shim entry point is supported")
    _stdio(Path(sys.argv[2]), sys.argv[3])
