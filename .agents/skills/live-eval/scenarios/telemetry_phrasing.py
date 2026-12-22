"""Error-alert and telemetry questions, in many phrasings, reach the telemetry setup guide.

Asks the real Chief each phrasing once (one Discovery ask each, all sent first, then
followed), on a slot whose Chief runs on a real model (Bedrock with AWS_PROFILE):
  SUPABUILD_DEV_SLOT=N python3 -I .agents/skills/live-eval/scripts/live_eval.py connect
  SUPABUILD_DEV_SLOT=N python3 -I .agents/skills/live-eval/scripts/live_eval.py run \
    .agents/skills/live-eval/scenarios/telemetry_phrasing.py [--only N[,N...]]

For each telemetry phrasing:
1. Chief calls workspace_setup_help with a telemetry topic (read from the slot's stored
   transcript in its Postgres container, supabuild-dev-N-postgres, team schema).
2. Its reply is the guide's `answer` word for word (MCP `read signals` gives the same
   guide for the same person), with no token value and no "SDK".
Two negatives: a webhook request gets the Webhooks guide, and chatter starts no telemetry
setup. Each ask calls the real model and takes about a minute; the run takes a few minutes.

Known failure: these asks come over MCP, and Chief sometimes answers them as from "an external
agent", without the guide. Until that is fixed the scenario stays red. Do not loosen it.
"""
import json
import os
import re
import subprocess
import sys
import time

print = __import__("functools").partial(print, flush=True)

TELEMETRY = [
    "tell me when my code errors",
    "set up error alerts",
    "ping me if checkout breaks",
    "notify me about production errors",
    "how do I get alerts for my app",
    "is Signals connected?",
    "is telemetry arriving?",
    "why wasn't I alerted?",
    "connect OpenTelemetry",
    "avísame cuando mi aplicación tenga errores",
]
WEBHOOK = "set up a webhook for thread updates"
CHATTER = "lol prod broke again"
WEBHOOK_TOPICS = {"webhooks", "webhook", "notifications"}
# The names Studio accepts for the telemetry guide (`parse_topic` in setup_help.rs).
TELEMETRY_TOPICS = {"telemetry", "otel", "opentelemetry", "signals", "error_telemetry", "alerts", "error_alerts"}
# A real bearer value, not the guide's `<your token>` placeholder.
SECRET = re.compile(r"Bearer(%20|\s)+(?!<your token>)[A-Za-z0-9._~+/=-]{12,}")

args = sys.argv[1:]
only = args[args.index("--only") + 1] if "--only" in args else None
cases = [(phrase, "telemetry") for phrase in TELEMETRY] + [(WEBHOOK, "webhooks"), (CHATTER, "none")]
if only:
    cases = [cases[int(i)] for i in only.split(",")]
POSTGRES = f"supabuild-dev-{os.environ.get('SUPABUILD_DEV_SLOT', '0')}-postgres"


def sql(query):
    out = subprocess.run(
        ["docker", "exec", POSTGRES, "psql", "-U", "supabuild", "-d", "supabuild", "-At", "-c", query],
        capture_output=True, text=True, check=True,
    )
    return [line for line in out.stdout.splitlines() if line]


def setup_help_calls(conversation):
    """Every workspace_setup_help call Chief made in this ask's conversation, with its input."""
    if not re.fullmatch(r"[0-9a-f-]{36}", conversation):
        return []
    # Studio's tables live in the stack's team schema, not public.
    schemas = sql("SELECT table_schema FROM information_schema.tables WHERE table_name='conversation_events'")
    rows = [row for schema in schemas for row in sql(
        "SELECT event FROM %s.conversation_events WHERE conversation_id='%s' "
        "AND event->>'type'='actions.requested' ORDER BY generation, harness_index" % (schema, conversation)
    )]
    calls = []
    for row in rows:
        for action in json.loads(row).get("data", {}).get("actions", []):
            name = action.get("toolName") or action.get("name") or ""
            if "setup_help" in name:
                calls.append(action.get("input") or {})
    return calls


def normalize(text):
    return re.sub(r"\s+", " ", text or "").strip()


guide = ev.call("read", path="signals")
ev.expect(not guide["isError"] and guide.get("answer"), "read signals gives the setup guide", guide)
expected = normalize(guide.get("answer"))
print("Guide state:", guide.get("state"))

asks = []
for number, (phrase, want) in enumerate(cases):
    ask = ev.call("create", path=f"discovery?key={ev.key(f'ask-{number}')}", body=phrase)
    ev.expect(not ask["isError"] and ask.get("invocationId"), f"ask accepted: {phrase}", ask)
    asks.append((phrase, want, ask.get("invocationId")))

for phrase, want, invocation in asks:
    if not invocation:
        continue
    done = ev.wait_discovery(invocation)
    reply = (done.get("result") or {}).get("text", "")
    time.sleep(2)  # the transcript copy lands with the read
    calls = setup_help_calls(invocation)
    topics = [re.sub(r"[-\s]+", "_", str(call.get("topic", "")).strip().lower()) for call in calls]
    print(f"--- {phrase!r}: status={done.get('status')} topics={topics}")
    print("    reply:", normalize(reply)[:300])
    if want == "telemetry":
        ev.expect(bool(TELEMETRY_TOPICS & set(topics)), f"{phrase}: workspace_setup_help topic telemetry", topics)
        ev.expect(normalize(reply) == expected, f"{phrase}: reply is the guide answer word for word",
                  {"reply": reply, "expected": guide.get("answer")})
        ev.expect(not SECRET.search(reply), f"{phrase}: no token value", reply)
        ev.expect("sdk" not in reply.lower(), f"{phrase}: no SDK", reply)
    elif want == "webhooks":
        ev.expect(bool(WEBHOOK_TOPICS & set(topics)), f"{phrase}: workspace_setup_help topic webhooks", topics)
        ev.expect("#settings/agents" in reply, f"{phrase}: reply links the Webhooks guide", reply)
        ev.expect(not TELEMETRY_TOPICS & set(topics), f"{phrase}: not the telemetry guide", topics)
    else:
        ev.expect(not TELEMETRY_TOPICS & set(topics), f"{phrase}: no telemetry setup", topics)
        ev.expect(normalize(reply) != expected, f"{phrase}: reply is not the setup guide", reply)
