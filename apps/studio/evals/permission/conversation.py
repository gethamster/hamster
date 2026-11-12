"""Record real Claude Code permission conversations with one pre-authorized MCP actor."""
from __future__ import annotations

import json
import os
import re
import shutil
import sys
import uuid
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

    def tools(self) -> list:
        return self.connected().rpc("tools/list", {})["tools"]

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


def converse(case_id: str, prompts: list[str], connection: dict, output_dir: Path,
             model: str | None = None) -> dict:
    """Run a fresh real Agent session; sensitive evidence stays in private output_dir.

    The caller supplies an already-authorized role, MCP URL and token. No sign-in,
    connection approval, scope change, retry or semantic grading is performed.
    Returned cost_usd values are API-price estimates, not subscription invoices.
    """
    role = connection["role"]
    if role not in ("instance", "account"):
        raise ValueError("connection role must be instance or account")
    if not connection.get("url") or not connection.get("token"):
        raise ValueError("connection requires the exact actor's MCP URL and token")
    output_dir = Path(output_dir).resolve()
    output_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    output_dir.chmod(0o700)
    state = output_dir / "connection.json"
    _private_json(state, {role: {"url": connection["url"], "token": connection["token"]}})
    remote = mcp_shim.Remote(connection["url"], connection["token"])
    _private_json(output_dir / "initialization.json", remote.initialization)
    inventory = remote.rpc("tools/list", {})
    _private_json(output_dir / "inventory.json", inventory)

    agent = onboarding_eval.Agent(output_dir, state, model, read_outputs=True)
    server = "hamster-instance" if role == "instance" else "hamster"
    config = {"mcpServers": {server: {"command": sys.executable,
              "args": ["-I", str(Path(__file__).resolve()), "--stdio", str(state), role]}}}
    agent.config.chmod(0o600)
    agent.config.write_text(json.dumps(config))
    agent.cwd.chmod(0o700)
    turns = []
    for index, prompt in enumerate(prompts, 1):
        capture_dir = output_dir / f"turn-{index:03d}"
        capture_dir.mkdir(mode=0o700)
        _private_json(capture_dir / "prompt.json", {"prompt": prompt})
        try:
            turn = agent.turn(prompt, capture_dir=capture_dir)
            turn["persisted_outputs"] = _archive_persisted_outputs(turn, capture_dir, agent.session)
            turns.append(turn)
            _private_json(capture_dir / "turn.json", turn)
        finally:
            # Claude may create local session artifacts with its own default modes.
            for path in output_dir.rglob("*"):
                if not path.is_symlink():
                    path.chmod(0o700 if path.is_dir() else 0o600)
    client, actual_model = _metadata(turns, model)
    usage = onboarding_eval.total_usage([turn["usage"] for turn in turns])
    # Tokens and model_calls are per-turn; Claude's resumed-session cost is cumulative.
    usage["cost_usd"] = turns[-1]["usage"].get("cost_usd", 0) if turns else 0
    result = {"case_id": case_id, "session_id": agent.session, "turns": turns,
              "usage": usage,
              "cost_basis": "Cumulative session API-price estimate from the last turn; not a subscription invoice",
              "inventory": inventory, "client": client, "model": actual_model}
    result["initialization"] = remote.initialization
    result["connector_initializations"] = [
        json.loads(path.read_text()) for path in sorted(output_dir.glob("connector-initialize-*.json"))]
    _private_json(output_dir / "conversation.json", result)
    return result


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] != "--stdio":
        raise SystemExit("Only the private --stdio MCP shim entry point is supported")
    _stdio(Path(sys.argv[2]), sys.argv[3])
