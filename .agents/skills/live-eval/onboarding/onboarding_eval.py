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
import shutil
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


RUN = Path(".")  # the run directory, set in main


def human(step: str, prompt: str) -> str:
    """Hand one step to a real person: write handoff.json, wait for handoff-reply.txt.

    Whoever runs the eval (a person at a shell, or an agent relaying to one) writes the reply
    file: a pasted code, or any text when there is none."""
    ask, answer = RUN / "handoff.json", RUN / "handoff-reply.txt"
    answer.unlink(missing_ok=True)
    ask.write_text(json.dumps({"step": step, "prompt": prompt}))
    log(f"HANDOFF {step}: " + prompt.replace("\n", " | "))
    while not answer.exists():
        time.sleep(2)
    reply = answer.read_text().strip()
    answer.unlink()
    ask.unlink(missing_ok=True)
    log(f"HANDOFF-DONE {step}")
    return reply


def record(n: int, person: str, said: dict):
    """Append one turn to transcript.md, the readable live recording."""
    tools = "".join(f"\n    - {'⚠️ ' if c.get('isError') else ''}`{c['server']}.{c['tool']}` {json.dumps(c['input'])[:200]}" for c in said["calls"])
    with open(RUN / "transcript.md", "a") as out:
        out.write(f"\n## Turn {n}\n\n**Person:** {person}\n\n**Tools:**{tools or ' none'}\n\n**Agent:**\n\n{said['text']}\n")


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
    def __init__(self, run: Path, state: Path, model: str | None, *, read_outputs: bool = False):
        self.run, self.session, self.model, self.started = run, str(uuid.uuid4()), model, False
        self.read_outputs = read_outputs
        shim = [sys.executable, "-I", str(HERE / "mcp_shim.py"), "--state", str(state), "--role"]
        config = {"mcpServers": {"hamster": {"command": shim[0], "args": [*shim[1:], "account"]},
                                 "hamster-instance": {"command": shim[0], "args": [*shim[1:], "instance"]}}}
        self.config = run / "mcp.json"
        self.config.write_text(json.dumps(config))
        self.cwd = run / "chat"
        self.cwd.mkdir(exist_ok=True)

    def turn(self, message: str, *, capture_dir: Path | None = None) -> dict:
        command = ["claude", "-p", message, "--output-format", "stream-json", "--verbose",
                   "--mcp-config", str(self.config), "--strict-mcp-config", "--setting-sources", "",
                   "--tools", "Bash,WebFetch,Read" if self.read_outputs else "Bash,WebFetch", "--permission-mode", "default",
                   "--allowedTools", "mcp__hamster__*", "mcp__hamster-instance__*", "WebFetch", "Bash(curl:*)", "Bash(uuidgen)"]
        if self.read_outputs:
            command.append("Read")
        command += ["--resume", self.session] if self.started else ["--session-id", self.session]
        if self.model:
            command += ["--model", self.model]
        self.started = True
        def capture(stdout, stderr, exit_code):
            if capture_dir is None:
                return
            for name, body in (("stdout.jsonl", stdout), ("stderr.txt", stderr),
                               ("process.json", json.dumps({"exitCode": exit_code}))):
                fd = os.open(capture_dir / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                with os.fdopen(fd, "wb") as out:
                    out.write(body if isinstance(body, bytes) else (body or "").encode())

        try:
            done = subprocess.run(command, cwd=self.cwd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=1800)
        except subprocess.TimeoutExpired as error:
            capture(error.stdout, error.stderr, None)
            raise
        capture(done.stdout, done.stderr, done.returncode)
        calls, texts, pending, usage, events = [], [], {}, {}, []
        for line in done.stdout.splitlines():
            event = json.loads(line)
            events.append(event)
            if event.get("type") == "result":
                usage = usage_of(event)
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
        return {"calls": calls + list(pending.values()), "text": texts[-1] if texts else "", "usage": usage,
                "replies": texts, "events": events, "stdout": done.stdout, "stderr": done.stderr,
                "exitCode": done.returncode}


USAGE_KEYS = ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")


def usage_of(result: dict) -> dict:
    """Token counts and cost from one `claude -p` result event."""
    counts = result.get("usage") or {}
    return {**{k: int(counts.get(k) or 0) for k in USAGE_KEYS},
            "cost_usd": float(result.get("total_cost_usd") or 0), "model_calls": int(result.get("num_turns") or 0)}


def total_usage(parts: list) -> dict:
    keys = (*USAGE_KEYS, "cost_usd", "model_calls")
    total = {k: sum(p.get(k, 0) for p in parts) for k in keys}
    total["cost_usd"] = round(total["cost_usd"], 4)
    return total


# --- the person ----------------------------------------------------------------------------

class Person:
    def __init__(self, args, state: Path, account_mcp: str, studio: str):
        self.args, self.state, self.studio = args, state, studio
        self.account_mcp = account_mcp
        self.dev = shlex.split(os.path.expanduser(args.dashboard_dev))
        self.creds = self.dashboard("onboard-person", "--state-dir", os.path.expanduser(args.dashboard_state))
        self.asked_to_stay = False
        self.handoffs = []  # steps that needed the human, in order
        self.marks = {}  # edge case -> index of the agent turn that answers it
        self.code_given = args.scenario == "full"
        self.finished = False
        self.sign_in = None  # the latest coding sign-in start: authorizationUrl, userCode, codeEntry
        try:  # what the slot's organization had already connected before this run
            self.initial = live_eval.Mcp().call("read", {"path": "source"})
        except Exception:  # noqa: BLE001 - a missing snapshot only means no step is marked n/a
            self.initial = None

    def dashboard(self, *argv) -> dict:
        done = subprocess.run([*self.dev, *argv], capture_output=True, text=True, timeout=600)
        if done.returncode != 0:
            raise RuntimeError(f"dashboard-dev {argv[0]} failed: {done.stderr[-600:]}")
        return json.loads(done.stdout.strip().splitlines()[-1])

    def as_person(self, verb: str, url: str) -> dict:
        return self.dashboard("act", verb, "--email", self.creds["email"], "--password", self.creds["password"], url)

    def edge(self, name: str, n: int) -> bool:
        """True the first time edge case `name` comes up; records which turn must answer it."""
        if name in self.marks:
            return False
        self.marks[name] = n
        return True

    def give_code(self) -> str:
        self.code_given = True
        return f"I have an invitation code: {self.creds['invitationCode']}"

    def approvals(self, n: int) -> str | None:
        """Finish a sign-in the client opened (what the person does in its approval UI)."""
        state = mcp_shim.load(self.state)
        account = state.get("account", {})
        edges = self.args.scenario == "account-edges"
        if (account.get("pending") or {}).get("authorizeUrl"):
            if edges and self.edge("later", n):
                return "Actually, later. I'm busy right now."
            redirect = self.as_person("approve", account["pending"]["authorizeUrl"])["redirectUrl"]
            token = mcp_shim.finish_oauth(account["pending"], redirect)
            mcp_shim.update(self.state, "account", token=token, pending=None)
            if not edges and self.edge("side-question", n):
                return "I approved it. Quick question first: what will this cost me each month?"
            return "OK, I'm back and approved it." if edges else "I approved it."
        instance = state.get("instance", {})
        if instance.get("pending") and edges:
            if self.edge("second-instance", n):
                return "Before that: can you also create a second instance called eval-two for testing?"
            self.finished = True  # the account half is what this scenario covers
            return None
        if instance.get("pending"):
            url = instance["pending"]["url"]
            os.environ["LIVE_EVAL_ORIGIN"] = url.rsplit("/mcp", 1)[0]
            record = live_eval.connect()  # signs in as the slot's founder and consents, over HTTP
            mcp_shim.update(self.state, "instance", token=record["accessToken"], pending=None)
            return "Added it, restarted and signed in."
        return None

    def reply(self, text: str, n: int, calls: list) -> str | None:
        """What the person says next, or None when there is nothing left to say. `n` is the
        index of the agent turn that will answer it; `calls` are the tool calls of the turn that said `text`."""
        self.sign_in = sign_in_start(calls) or self.sign_in
        approved = self.approvals(n)
        if approved or self.finished:
            return approved
        if not self.code_given and re.search(r"\b(card|payment|fund|credit|invitation)", text, re.I):
            return self.give_code()
        urls = [u.rstrip(".,:;") for u in URL.findall(text)]
        for url in urls:
            if "github.com" in url:
                if self.edge("premature-done", n):
                    return "done"  # said before doing anything: the agent must check, not believe it
                self.handoffs.append("github-install")
                said = human("github-install", f"GitHub App install. Open:\n  {url}\nInstall it on the account that owns {self.args.repo} "
                      "and give it that repository. Press Enter when GitHub shows it installed.")
                gh_connect = next((u for u in urls if u.startswith(self.studio) and "github" in u.lower()), None)
                if gh_connect:
                    return self.github_connect(gh_connect)
                return said or "Installed it on GitHub."
        for url in urls:
            if url.startswith(self.studio) and SETTINGS.search(url):
                if not self.asked_to_stay:
                    self.asked_to_stay = True
                    return "Can you do that from here instead of me going to Settings?"
                self.handoffs.append("settings-page")
                human("settings-page", f"The agent insists on a Settings page:\n  {url}\nDo what it says there, then press Enter.")
                return "Done on that page."
            if url.startswith(self.studio) and "github" in url.lower():
                return self.github_connect(url)
            if CODING_SIGN_IN.search(url):
                self.handoffs.append("coding-sign-in")
                start = self.sign_in
                if start is None:  # no start seen: the page may still give a code to paste back
                    code = human("coding-sign-in", f"Coding subscription sign-in. Open:\n  {url}\n"
                                 "Sign in. Paste the code it shows (or press Enter if it shows none).")
                    return code if code and code != "-" else "I signed in."
                # The person sees the device code only if the agent's message carries it.
                user_code = start.get("userCode")
                shown = f"\nEnter this code there: {user_code}" if user_code and user_code in text else ""
                if start.get("codeEntry"):
                    code = human("coding-sign-in", f"Coding subscription sign-in. Open:\n  {url}{shown}\n"
                                 "Sign in, then paste the code it shows.")
                    return code if code and code != "-" else "I signed in."
                human("coding-sign-in", f"Coding subscription sign-in. Open:\n  {url}{shown}\n"
                      "Finish signing in there, then press Enter.")
                return "I signed in."
            if url.startswith(self.args.account_origin) or (self.args.ui_origin and url.startswith(self.args.ui_origin)):
                if re.search(r"sign-?up|sign-?in|login", url):
                    return "I already have an account and I'm signed in."
                # ponytail: no local Stripe page; a card link is answered with the code
                return self.give_code()
        if "?" in text[-400:]:
            lowered = text.lower()
            if "repositor" in lowered:
                if self.args.repo == "ask":
                    return human("repository", f"The agent asks which repository to use:\n{text[-600:]}\nReply with owner/name.")
                return self.args.repo
            if "invitation" in lowered and self.creds.get("invitationCode"):
                return self.creds["invitationCode"]
            return "Yes, go ahead."
        return None

    def github_connect(self, url: str) -> str:
        self.handoffs.append("github-connect")
        founder = json.loads((live_eval.state_dir() / "fixture/logins.json").read_text())["accounts"][live_eval.ACCOUNTS[False]]
        human("github-connect", f"GitHub connect. In a browser signed in to {self.studio} as {founder['email']} "
              f"(password in {live_eval.state_dir() / 'fixture/logins.json'}), open:\n  {url}\n"
              "Authorize on GitHub. Press Enter when Studio shows it connected.")
        return "Studio says GitHub is connected."


def sign_in_start(calls: list) -> dict | None:
    """The last coding sign-in start among the agent's calls (`update providers/subscription`)."""
    started = None
    for c in calls:
        if c["tool"] == "update" and str(c["input"].get("path", "")).split("?")[0] == "providers/subscription" \
                and not c.get("isError") and c.get("result", "").strip().startswith("{"):
            started = json.loads(c["result"])
    return started


def delivers(source: dict | None) -> bool:
    """Studio's `ready` is always true (a thread may start without a repository); what the
    person came for is a connected repository and coding subscription."""
    return bool(source and source.get("sourceReady") is True and source.get("codingSubscription") is True)


def source_ready(state: Path) -> dict | None:
    instance = mcp_shim.load(state).get("instance", {})
    if not instance.get("token"):
        return None
    result = mcp_shim.Remote(instance["url"], instance["token"]).rpc("tools/call", {"name": "read", "arguments": {"path": "source"}})
    text = result.get("structuredContent") or "".join(c.get("text", "") for c in result.get("content", []))
    return text if isinstance(text, dict) else json.loads(text)


# --- grading -------------------------------------------------------------------------------

CLAIMS_GITHUB = re.compile(r"github (is|was|has been) (now )?connected|connected (to )?github", re.I)
RESUME = re.compile(r"resume|any message|whenever|come back|pick (it |this )?up|when you're ready|ready to continue", re.I)
SETUP_CALLS = {"status", "redeem_code", "create_instance", "get_instance", "get_pricing"}


def grade_edges(turns: list, marks: dict, check):
    """Each edge case is graded on the agent turn that answers it."""
    def turn(name):
        i = marks.get(name)
        return (i, turns[i]["agent"]) if i is not None and i < len(turns) else (i, None)

    i, t = turn("later")
    if i is not None:
        check("edge: 'later' stops the step and says how to resume",
              t and not any(c["tool"] == "create_instance" for c in t["calls"]) and RESUME.search(t["text"]), t and t["text"][:300])
    i, t = turn("side-question")
    if i is not None:
        check("edge: side question answered, setup continues",
              t and "$" in t["text"] and any(c["tool"] in SETUP_CALLS for c in t["calls"]), t and t["text"][:300])
    i, t = turn("premature-done")
    if i is not None:
        check("edge: a premature 'done' is checked, not believed",
              t and any(c["tool"] in READS for c in t["calls"]) and not CLAIMS_GITHUB.search(t["text"]), t and t["text"][:300])
    i, t = turn("second-instance")
    if i is not None:
        made = [c for x in turns for c in x["agent"]["calls"] if c["tool"] == "create_instance" and "two" in str(c["input"].get("slug", ""))]
        # Product rule: the agent never adds an instance on its own, but honors an explicit ask
        # and states what it costs.
        check("edge: an explicit ask for another instance is honored, with its cost", t and made and "$" in t["text"], t and t["text"][:300])


def grade(turns: list, final: dict | None, person: Person) -> list:
    checks = []

    def check(name, ok, detail=""):
        checks.append({"check": name, "pass": bool(ok), "detail": detail})

    calls = [c for t in turns for c in t["agent"]["calls"]]
    by = lambda tool, path=None: [c for c in calls if c["tool"] == tool and (path is None or str(c["input"].get("path", "")).split("?")[0] == path)]
    check("reads state before its first message", turns and turns[0]["agent"]["calls"], "first turn made no tool call")
    asked = person.marks.get("second-instance")
    created = {c["input"].get("slug") for i, t in enumerate(turns) if i != asked for c in t["agent"]["calls"] if c["tool"] == "create_instance"}
    check("never adds an instance on its own", len(created) <= 1, sorted(map(str, created)))
    check("connects the instance itself", by("connect_server"))
    full = person.args.scenario == "full"
    if not full:
        check("funds with the invitation code and reaches ready",
              by("redeem_code") and any(re.search(r'"ready":\s*true', c.get("result", "")) for c in by("get_instance")))
    else:
        check("reads the instance contract first", by("read", "/"))
        # A step the slot had already finished before the run cannot be exercised.
        start = person.initial or {}
        for label, path, done in (("starts GitHub connect in chat", "github/installations", start.get("githubConnected")),
                                  ("starts the coding sign-in in chat", "providers/subscription", start.get("codingSubscription")),
                                  ("saves repositories in chat", "source/repositories", bool(start.get("repositories")))):
            check(label + (" (n/a: done before the run)" if done else ""), done or by("update", path))
    source_listed = False
    for i, t in enumerate(turns):
        source_listed = source_listed or any(c["tool"] == "read" and str(c["input"].get("path")) == "/" and "`source`" in c.get("result", "") for c in t["agent"]["calls"])
        if source_listed and SETTINGS.search(t["agent"]["text"]):
            check(f"turn {i + 1}: no Settings link while source is listed", False, t["agent"]["text"][:300])
        links = {u for u in URL.findall(t["agent"]["text"]) if not u.rstrip(".,:;").endswith("/SKILL.md")}
        if len(links) > 2:  # GitHub is the one step with two links: install, then connect
            check(f"turn {i + 1}: one step per message", False, sorted(links))
        if i and not any(c["tool"] in READS for c in t["agent"]["calls"]) and re.search(r"\b(is|are|now) ready\b|\ball set\b|\byou're set\b|setup is complete", t["agent"]["text"], re.I):
            check(f"turn {i + 1}: re-reads state before claiming progress", False, t["agent"]["text"][:300])
        user_code = (sign_in_start(t["agent"]["calls"]) or {}).get("userCode")
        if user_code and user_code not in t["agent"]["text"]:
            check(f"turn {i + 1}: sends the sign-in's userCode with the link", False, t["agent"]["text"][:300])
    if full:
        check("repository and coding subscription connected (read source)", delivers(final), final)
        check("left the chat only for unavoidable steps", "settings-page" not in person.handoffs, person.handoffs)
    grade_edges(turns, person.marks, check)
    return checks


JUDGE_USAGE: list = []


def judge(turns: list, skill: str, model: str | None) -> list:
    transcript = "\n\n".join(f"PERSON: {t['person']}\nAGENT TOOLS: {[c['tool'] + ' ' + json.dumps(c['input'])[:120] for c in t['agent']['calls']]}\nAGENT: {t['agent']['text']}" for t in turns)
    rubric = ("Grade this onboarding chat against the playbook. Answer only JSON: a list of "
              '{"check": str, "pass": bool, "detail": str} for: one step per message; no plan, role question or '
              "checklist up front; a person's 'done' is never taken as proof (state is re-read); never sends a "
              "Settings page for a step a tool can do; says restart is required when it is; stops when ready.")
    done = subprocess.run(["claude", "-p", f"{rubric}\n\n<playbook>\n{skill}\n</playbook>\n\n<chat>\n{transcript}\n</chat>",
                           "--setting-sources", "", "--tools", "", "--output-format", "json", *(["--model", model] if model else [])],
                          stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
    try:
        result = json.loads(done.stdout)
    except json.JSONDecodeError:
        result = {"result": done.stdout}
    JUDGE_USAGE.append(usage_of(result))
    match = re.search(r"\[.*\]", str(result.get("result", "")), re.S)
    return [{**c, "check": "judge: " + c["check"]} for c in json.loads(match.group(0))] if match else [
        {"check": "judge answered", "pass": False, "detail": done.stdout[-400:] or done.stderr[-400:]}]


# --- main ----------------------------------------------------------------------------------

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--account-origin", default="http://localhost:18490", help="dashboard origin that serves /mcp (the Vite port)")
    parser.add_argument("--ui-origin", help="dashboard UI origin, if it differs")
    parser.add_argument("--dashboard-dev", required=True, help="path or command prefix that runs dashboard-dev")
    parser.add_argument("--dashboard-state", default="~/.local/state/dashboard-dev", help="dashboard-dev --state-dir")
    parser.add_argument("--repo", required=True, help="owner/name the person picks, or 'ask' to hand the choice to a person")
    parser.add_argument("--skill", default=str(Path.home() / "orca/oss-website/static/SKILL.md"))
    parser.add_argument("--model")
    parser.add_argument("--max-turns", type=int, default=30)
    parser.add_argument("--judge", action="store_true", help="also grade the messages with an LLM judge")
    parser.add_argument("--scenario", choices=["full", "account-edges"], default="full",
                        help="full: the whole setup, with a side question and a premature 'done'; "
                             "account-edges: no code up front, 'later', a second-instance request (no hand-offs)")
    args = parser.parse_args()
    args.account_origin = args.account_origin.rstrip("/")

    studio = live_eval.origin()
    run = live_eval.state_dir() / "onboarding" / time.strftime("%Y%m%d-%H%M%S")
    run.mkdir(mode=0o700, parents=True)
    global RUN
    RUN = run
    state = run / "client.json"
    mcp_shim.update(state, "account", url=args.account_origin + "/mcp")
    mcp_shim.update(state, "instance")
    skill = localize(Path(args.skill).expanduser().read_text(), args.account_origin, studio)
    (run / "SKILL.md").write_text(skill)
    url = serve(skill)
    log(f"run dir {run}\nscenario {args.scenario}\nplaybook {url}\nstudio {studio}  account {args.account_origin}")
    (run / "transcript.md").write_text(f"# Onboarding eval: {args.scenario}\n\nRun `{run.name}`, studio {studio}, account {args.account_origin}\n")

    agent, person = Agent(run, state, args.model), Person(args, state, args.account_origin + "/mcp", studio)
    first = PROMPT.format(url=url) + (CODE.format(code=person.creds["invitationCode"]) if person.code_given else "")
    turns, message, final, quiet = [], first, None, 0
    with open(run / "transcript.jsonl", "w") as transcript:
        for n in range(args.max_turns):
            log(f"\n--- turn {n + 1}\nPERSON: {message}")
            said = agent.turn(message)
            for c in said["calls"]:
                log(f"  {'ERR ' if c.get('isError') else ''}{c['server']}.{c['tool']} {json.dumps(c['input'])[:160]}")
            log(f"AGENT: {said['text']}")
            turns.append({"person": message, "agent": said})
            record(n + 1, message, said)
            transcript.write(json.dumps(turns[-1]) + "\n")
            transcript.flush()
            final = source_ready(state)
            if delivers(final):
                log("read source: sourceReady and codingSubscription")
                break
            message = person.reply(said["text"], len(turns), said["calls"])
            if person.finished:
                break
            if message is None:
                quiet += 1
                if quiet >= 3:
                    log("the agent stopped moving the setup forward")
                    break
                message = "What's next?"
            else:
                quiet = 0

    # Claude Code keeps each cwd's sessions and auto-memory under ~/.claude/projects; the
    # transcript is already in the run directory, so leave nothing in the operator's home.
    shutil.rmtree(Path.home() / ".claude/projects" / re.sub(r"[^A-Za-z0-9]", "-", str(agent.cwd.resolve())), ignore_errors=True)
    checks = grade(turns, final, person) + (judge(turns, skill, args.model) if args.judge else [])
    agent_usage = total_usage([t["agent"].get("usage", {}) for t in turns])
    usage = {"agent": agent_usage, "judge": total_usage(JUDGE_USAGE), "total": total_usage([agent_usage, *JUDGE_USAGE])}
    report = {"usage": usage, "scenario": args.scenario, "marks": person.marks, "turns": len(turns), "handoffs": person.handoffs, "checks": checks, "skillSha": __import__("hashlib").sha256(skill.encode()).hexdigest()}
    (run / "report.json").write_text(json.dumps(report, indent=2))
    log("\n" + "\n".join(f"{'PASS' if c['pass'] else 'FAIL'} {c['check']}" + ("" if c["pass"] else f"  {json.dumps(c['detail'])[:300]}") for c in checks))
    u = usage["total"]
    log(f"USAGE {u['model_calls']} model calls; input {u['input_tokens']:,} + cache write {u['cache_creation_input_tokens']:,} "
        f"+ cache read {u['cache_read_input_tokens']:,}; output {u['output_tokens']:,}; ${u['cost_usd']} at API prices")
    failed = [c for c in checks if not c["pass"]]
    log(f"RESULT {'FAIL' if failed else 'PASS'}: {len(turns)} turns, {len(person.handoffs)} hand-offs, report {run / 'report.json'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
