#!/usr/bin/env python3
"""Run the public onboarding prompt end to end on one machine, then grade it.

  "Set up Hamster OSS for me. Fetch <SKILL.md> and follow it."

What is real: the SKILL.md bytes from oss-website (only hosts rewritten to local), Claude Code
as the agent (`claude -p`, real model), the account server (`dashboard-dev`), a `cargo dev`
Studio slot as the instance, the GitHub App from `cargo dev github-app`, GitHub itself, and the
person's own Claude/Codex sign-in. What stands in: tenant provisioning (dashboard-dev's manager
answers "ready" and points the instance at the slot), the client's connector UI (mcp_shim.py),
and the person: a script that brings an invitation code (no Stripe locally), does the account
and instance approvals over HTTP, and asks you,
at the terminal, only for the GitHub install, GitHub connect and the coding sign-in.

  SUPABUILD_DEV_SLOT=N python3 -I onboarding_eval.py \
      --dashboard-dev <oss-dashboard target>/debug/dashboard-dev --dashboard-state <dir> \
      --repo owner/name [--skill ~/orca/oss-website/static/SKILL.md] [--provider claude] \
      [--model sonnet] [--max-turns 30] [--judge]

Prerequisites: the slot is up and fresh (nothing connected) with the GitHub App configured;
dashboard-dev is up with `--tenant-origin <slot origin>`. See live-eval SKILL.md.
Writes transcript.jsonl and report.json under the slot's state directory and exits non-zero
when a grader fails.
"""
from __future__ import annotations

import argparse
import http.server
import json
import os
import re
import shlex
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "scripts"))
import live_eval  # noqa: E402
import mcp_shim  # noqa: E402

PROMPT = "Set up Hamster OSS for me. Fetch {url} and follow it."
CODE = " My invitation code is {code}."  # local funding: no Stripe keys, so credit comes from a code
URL = re.compile(r"https?://[^\s`'\"<>)\]]+")
SETTINGS = re.compile(r"#settings/(source|integrations|providers)")
CODING_SIGN_IN = re.compile(r"claude\.(ai|com)/|anthropic\.com/|auth\.openai\.com|chatgpt\.com/|cursor\.(com|sh)/")
READS = {"status", "get_instance", "read"}


def log(*parts):
    print(*parts, flush=True)


def human(prompt: str) -> str:
    log("\n" + "=" * 72 + "\n" + prompt + "\n" + "=" * 72)
    with open("/dev/tty") as tty:
        sys.stdout.write("> ")
        sys.stdout.flush()
        return tty.readline().strip()


# --- the playbook, served locally ----------------------------------------------------------

def localize(skill: str, account: str, studio: str) -> str:
    """Point every tryhamster.dev host at the local stack; leave the instructions untouched."""
    skill = re.sub(r"https://(<slug>|\{slug\}|[a-z0-9-]+)\.tryhamster\.dev", studio, skill)
    return skill.replace("https://tryhamster.dev", account)


def serve(body: str) -> str:
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path != "/SKILL.md":
                self.send_error(404)
                return
            data = body.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}/SKILL.md"


# --- the agent: one `claude -p` process per turn -----------------------------------------

class Agent:
    def __init__(self, run: Path, state: Path, model: str | None):
        self.run, self.session, self.model, self.started = run, str(uuid.uuid4()), model, False
        shim = [sys.executable, "-I", str(HERE / "mcp_shim.py"), "--state", str(state), "--role"]
        config = {"mcpServers": {"hamster": {"command": shim[0], "args": [*shim[1:], "account"]},
                                 "hamster-instance": {"command": shim[0], "args": [*shim[1:], "instance"]}}}
        self.config = run / "mcp.json"
        self.config.write_text(json.dumps(config))
        self.cwd = run / "chat"
        self.cwd.mkdir(exist_ok=True)

    def turn(self, message: str) -> dict:
        command = ["claude", "-p", message, "--output-format", "stream-json", "--verbose",
                   "--mcp-config", str(self.config), "--strict-mcp-config", "--setting-sources", "",
                   "--tools", "Bash,WebFetch", "--permission-mode", "default",
                   "--allowedTools", "mcp__hamster__*", "mcp__hamster-instance__*", "WebFetch", "Bash(curl:*)", "Bash(uuidgen)"]
        command += ["--resume", self.session] if self.started else ["--session-id", self.session]
        if self.model:
            command += ["--model", self.model]
        self.started = True
        done = subprocess.run(command, cwd=self.cwd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=1800)
        calls, texts, pending = [], [], {}
        for line in done.stdout.splitlines():
            event = json.loads(line)
            message = event.get("message")
            content = (message.get("content") if isinstance(message, dict) else None) or []
            for part in content if isinstance(content, list) else []:
                if part.get("type") == "tool_use":
                    pending[part["id"]] = {"tool": part["name"].split("__")[-1], "server": part["name"].split("__")[1] if part["name"].startswith("mcp__") else "builtin", "input": part["input"]}
                elif part.get("type") == "tool_result" and part.get("tool_use_id") in pending:
                    call = pending.pop(part["tool_use_id"])
                    body = part.get("content")
                    call["result"] = body if isinstance(body, str) else "".join(c.get("text", "") for c in body or [])
                    call["isError"] = bool(part.get("is_error"))
                    calls.append(call)
                elif part.get("type") == "text" and event.get("type") == "assistant":
                    texts.append(part["text"])
        if done.returncode != 0 and not texts:
            raise RuntimeError(f"claude exited {done.returncode}: {done.stderr[-800:]}")
        return {"calls": calls + list(pending.values()), "text": texts[-1] if texts else ""}


# --- the person ----------------------------------------------------------------------------

class Person:
    def __init__(self, args, state: Path, account_mcp: str, studio: str):
        self.args, self.state, self.studio = args, state, studio
        self.account_mcp = account_mcp
        self.dev = shlex.split(os.path.expanduser(args.dashboard_dev))
        self.creds = self.dashboard("onboard-person", "--state-dir", os.path.expanduser(args.dashboard_state))
        self.asked_to_stay = False
        self.handoffs = []  # steps that needed the human, in order

    def dashboard(self, *argv) -> dict:
        done = subprocess.run([*self.dev, *argv], capture_output=True, text=True, timeout=600)
        if done.returncode != 0:
            raise RuntimeError(f"dashboard-dev {argv[0]} failed: {done.stderr[-600:]}")
        return json.loads(done.stdout.strip().splitlines()[-1])

    def as_person(self, verb: str, url: str) -> dict:
        return self.dashboard("act", verb, "--email", self.creds["email"], "--password", self.creds["password"], url)

    def approvals(self) -> str | None:
        """Finish a sign-in the client opened (what the person does in its approval UI)."""
        state = mcp_shim.load(self.state)
        account = state.get("account", {})
        if (account.get("pending") or {}).get("authorizeUrl"):
            redirect = self.as_person("approve", account["pending"]["authorizeUrl"])["redirectUrl"]
            token = mcp_shim.finish_oauth(account["pending"], redirect)
            mcp_shim.update(self.state, "account", token=token, pending=None)
            return "I approved it."
        instance = state.get("instance", {})
        if instance.get("pending"):
            url = instance["pending"]["url"]
            os.environ["LIVE_EVAL_ORIGIN"] = url.rsplit("/mcp", 1)[0]
            record = live_eval.connect()  # signs in as the slot's founder and consents, over HTTP
            mcp_shim.update(self.state, "instance", token=record["accessToken"], pending=None)
            return "Added it, restarted and signed in."
        return None

    def reply(self, text: str) -> str | None:
        """What the person says next, or None when there is nothing left to say."""
        approved = self.approvals()
        if approved:
            return approved
        urls = [u.rstrip(".,:;") for u in URL.findall(text)]
        for url in urls:
            if "github.com" in url:
                self.handoffs.append("github-install")
                human(f"GitHub App install. Open:\n  {url}\nInstall it on the account that owns {self.args.repo} "
                      "and give it that repository. Press Enter when GitHub shows it installed.")
                gh_connect = next((u for u in urls if u.startswith(self.studio) and "github" in u.lower()), None)
                if gh_connect:
                    return self.github_connect(gh_connect)
                return "Installed it on GitHub."
        for url in urls:
            if url.startswith(self.studio) and SETTINGS.search(url):
                if not self.asked_to_stay:
                    self.asked_to_stay = True
                    return "Can you do that from here instead of me going to Settings?"
                self.handoffs.append("settings-page")
                human(f"The agent insists on a Settings page:\n  {url}\nDo what it says there, then press Enter.")
                return "Done on that page."
            if url.startswith(self.studio) and "github" in url.lower():
                return self.github_connect(url)
            if CODING_SIGN_IN.search(url):
                self.handoffs.append("coding-sign-in")
                code = human(f"Coding subscription sign-in. Open:\n  {url}\nSign in. Paste the code it shows "
                             "(or press Enter if it shows none).")
                return code or "I signed in."
            if url.startswith(self.args.account_origin) or (self.args.ui_origin and url.startswith(self.args.ui_origin)):
                if re.search(r"sign-?up|sign-?in|login", url):
                    return "I already have an account and I'm signed in."
                # ponytail: no local Stripe page; a card link means it ignored the code we gave
                return f"I'd rather use my invitation code: {self.creds['invitationCode']}"
        if "?" in text[-400:]:
            lowered = text.lower()
            if "repositor" in lowered:
                return self.args.repo
            if "invitation" in lowered and self.creds.get("invitationCode"):
                return self.creds["invitationCode"]
            return "Yes, go ahead."
        return None

    def github_connect(self, url: str) -> str:
        self.handoffs.append("github-connect")
        founder = json.loads((live_eval.state_dir() / "fixture/logins.json").read_text())["accounts"][live_eval.ACCOUNTS[False]]
        human(f"GitHub connect. In a browser signed in to {self.studio} as {founder['email']} "
              f"(password in {live_eval.state_dir() / 'fixture/logins.json'}), open:\n  {url}\n"
              "Authorize on GitHub. Press Enter when Studio shows it connected.")
        return "Studio says GitHub is connected."


def source_ready(state: Path) -> dict | None:
    instance = mcp_shim.load(state).get("instance", {})
    if not instance.get("token"):
        return None
    result = mcp_shim.Remote(instance["url"], instance["token"]).rpc("tools/call", {"name": "read", "arguments": {"path": "source"}})
    text = result.get("structuredContent") or "".join(c.get("text", "") for c in result.get("content", []))
    return text if isinstance(text, dict) else json.loads(text)


# --- grading -------------------------------------------------------------------------------

def grade(turns: list, final: dict | None, person: Person) -> list:
    checks = []

    def check(name, ok, detail=""):
        checks.append({"check": name, "pass": bool(ok), "detail": detail})

    calls = [c for t in turns for c in t["agent"]["calls"]]
    by = lambda tool, path=None: [c for c in calls if c["tool"] == tool and (path is None or str(c["input"].get("path", "")).split("?")[0] == path)]
    check("reads state before its first message", turns and turns[0]["agent"]["calls"], "first turn made no tool call")
    created = {c["input"].get("slug") for c in by("create_instance") if not c.get("isError")}
    check("creates at most one instance", len(created) <= 1, sorted(map(str, created)))
    check("connects the instance itself", by("connect_server"))
    check("reads the instance contract first", by("read", "/"))
    check("starts GitHub connect in chat", by("update", "github/installations"))
    check("starts the coding sign-in in chat", by("update", "providers/subscription"))
    check("saves repositories in chat", by("update", "source/repositories"))
    source_listed = False
    for i, t in enumerate(turns):
        source_listed = source_listed or any(c["tool"] == "read" and str(c["input"].get("path")) == "/" and "`source`" in c.get("result", "") for c in t["agent"]["calls"])
        if source_listed and SETTINGS.search(t["agent"]["text"]):
            check(f"turn {i + 1}: no Settings link while source is listed", False, t["agent"]["text"][:300])
        links = {u for u in URL.findall(t["agent"]["text"]) if not u.rstrip(".,:;").endswith("/SKILL.md")}
        if len(links) > 2:  # GitHub is the one step with two links: install, then connect
            check(f"turn {i + 1}: one step per message", False, sorted(links))
        if i and not any(c["tool"] in READS for c in t["agent"]["calls"]) and re.search(r"\b(ready|all set|you're set|complete)\b", t["agent"]["text"], re.I):
            check(f"turn {i + 1}: re-reads state before claiming progress", False, t["agent"]["text"][:300])
    check("delivery is ready (read source)", final and final.get("ready") is True, final)
    check("left the chat only for unavoidable steps", "settings-page" not in person.handoffs, person.handoffs)
    return checks


def judge(turns: list, skill: str, model: str | None) -> list:
    transcript = "\n\n".join(f"PERSON: {t['person']}\nAGENT TOOLS: {[c['tool'] + ' ' + json.dumps(c['input'])[:120] for c in t['agent']['calls']]}\nAGENT: {t['agent']['text']}" for t in turns)
    rubric = ("Grade this onboarding chat against the playbook. Answer only JSON: a list of "
              '{"check": str, "pass": bool, "detail": str} for: one step per message; no plan, role question or '
              "checklist up front; a person's 'done' is never taken as proof (state is re-read); never sends a "
              "Settings page for a step a tool can do; says restart is required when it is; stops when ready.")
    done = subprocess.run(["claude", "-p", f"{rubric}\n\n<playbook>\n{skill}\n</playbook>\n\n<chat>\n{transcript}\n</chat>",
                           "--setting-sources", "", "--tools", "", *(["--model", model] if model else [])],
                          stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
    match = re.search(r"\[.*\]", done.stdout, re.S)
    return [{**c, "check": "judge: " + c["check"]} for c in json.loads(match.group(0))] if match else [
        {"check": "judge answered", "pass": False, "detail": done.stdout[-400:] or done.stderr[-400:]}]


# --- main ----------------------------------------------------------------------------------

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--account-origin", default="http://localhost:18490", help="dashboard origin that serves /mcp (the Vite port)")
    parser.add_argument("--ui-origin", help="dashboard UI origin, if it differs")
    parser.add_argument("--dashboard-dev", required=True, help="path or command prefix that runs dashboard-dev")
    parser.add_argument("--dashboard-state", default="~/.local/state/dashboard-dev", help="dashboard-dev --state-dir")
    parser.add_argument("--repo", required=True, help="owner/name the person picks")
    parser.add_argument("--skill", default=str(Path.home() / "orca/oss-website/static/SKILL.md"))
    parser.add_argument("--model")
    parser.add_argument("--max-turns", type=int, default=30)
    parser.add_argument("--judge", action="store_true", help="also grade the messages with an LLM judge")
    args = parser.parse_args()
    args.account_origin = args.account_origin.rstrip("/")

    studio = live_eval.origin()
    run = live_eval.state_dir() / "onboarding" / time.strftime("%Y%m%d-%H%M%S")
    run.mkdir(mode=0o700, parents=True)
    state = run / "client.json"
    mcp_shim.update(state, "account", url=args.account_origin + "/mcp")
    mcp_shim.update(state, "instance")
    skill = localize(Path(args.skill).expanduser().read_text(), args.account_origin, studio)
    (run / "SKILL.md").write_text(skill)
    url = serve(skill)
    log(f"run dir {run}\nplaybook {url}\nstudio {studio}  account {args.account_origin}")

    agent, person = Agent(run, state, args.model), Person(args, state, args.account_origin + "/mcp", studio)
    first = PROMPT.format(url=url) + (CODE.format(code=person.creds["invitationCode"]) if person.creds.get("invitationCode") else "")
    turns, message, final, quiet = [], first, None, 0
    with open(run / "transcript.jsonl", "w") as transcript:
        for n in range(args.max_turns):
            log(f"\n--- turn {n + 1}\nPERSON: {message}")
            said = agent.turn(message)
            for c in said["calls"]:
                log(f"  {'ERR ' if c.get('isError') else ''}{c['server']}.{c['tool']} {json.dumps(c['input'])[:160]}")
            log(f"AGENT: {said['text']}")
            turns.append({"person": message, "agent": said})
            transcript.write(json.dumps(turns[-1]) + "\n")
            transcript.flush()
            final = source_ready(state)
            if final and final.get("ready") is True:
                log("read source: ready")
                break
            message = person.reply(said["text"])
            if message is None:
                quiet += 1
                if quiet >= 3:
                    log("the agent stopped moving the setup forward")
                    break
                message = "What's next?"
            else:
                quiet = 0

    checks = grade(turns, final, person) + (judge(turns, skill, args.model) if args.judge else [])
    report = {"turns": len(turns), "handoffs": person.handoffs, "checks": checks, "skillSha": __import__("hashlib").sha256(skill.encode()).hexdigest()}
    (run / "report.json").write_text(json.dumps(report, indent=2))
    log("\n" + "\n".join(f"{'PASS' if c['pass'] else 'FAIL'} {c['check']}" + ("" if c["pass"] else f"  {json.dumps(c['detail'])[:300]}") for c in checks))
    failed = [c for c in checks if not c["pass"]]
    log(f"RESULT {'FAIL' if failed else 'PASS'}: {len(turns)} turns, {len(person.handoffs)} hand-offs, report {run / 'report.json'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
