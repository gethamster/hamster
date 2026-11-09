"""A person asks for coding work before setup is done; their agent leads them through it in chat.

Run on a fresh slot, before the member connects a coding subscription. The founder is an
organization admin and can accept the scope Chief drafts; --teammate covers the member path
(steps 1-3 only: a member cannot accept the scope, so no thread starts):
  live_eval.py run [--teammate] scenarios/setup_readiness.py [--receiver URL [--receiver-log FILE]] [--thread | --thread-id ID] [--sign-in claude|codex]

1. read source names what is missing, and the in-chat step for it, not only Settings.
2. update github/installations: an admin gets one-use links; anyone else is told an admin
   must do it; an installation without a GitHub App answers not_configured (no retry).
3. --receiver: an HTTPS receiver that echoes `{"challenge"}` on verification POSTs. The
   webhook subscribes to setup.updated, and so does an MCP Events subscription.
4. --thread: ask Chief for coding work (accepting a proposed scope as the person would). The
   thread blocks on the subscription and its attention names the in-chat sign-in.
5. --sign-in: start the in-chat sign-in. A person opens the printed link and writes the code
   to the printed file (Codex needs no code). The sign-in connects, the webhook records a new
   delivery without anyone saying "done", and read source shows the subscription.
6. --thread with --sign-in: the blocked thread resumes on its own and its coding session is
   logged in (no "Not logged in" question).
Steps 4-6 call the real Chief, delivery agent and models, and take minutes.
"""
import base64
import json
import os
import re
import sys
import tempfile
import time

print = __import__("functools").partial(print, flush=True)  # links must show while the run waits

args = sys.argv[1:]


def option(name):
    return args[args.index(name) + 1] if name in args else None


RECEIVER = option("--receiver")
# The receiver's local log, one JSON line per POST with its raw "body" (setup.updated is
# best-effort and does not move the webhook's lastDeliveryAt).
RECEIVER_LOG = option("--receiver-log")
SIGN_IN = option("--sign-in")
THREAD = "--thread" in args
THREAD_ID = option("--thread-id")  # reuse a thread already blocked on the subscription
UUID = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"

# 1. Readiness names the in-chat steps.
source = ev.call("read", path="source")
ev.expect(not source["isError"], "read source answers", source)
next_step = source.get("nextStep", "")
print("nextStep:", next_step)
if source.get("codingSubscription") is False:
    ev.expect("providers/subscription" in next_step, "a missing subscription names the in-chat sign-in", next_step)
admin = source.get("canConfigure")

# 2. GitHub connect from chat.
github = ev.call("update", path="github/installations")
if source.get("appConfigured") is False:
    error = github.get("error", {})
    ev.expect(error.get("code") == "not_configured" and error.get("retryable") is False,
              "no GitHub App: not_configured, not retryable", github)
elif admin:
    ev.expect(not github["isError"] and github.get("installUrl") and github.get("redirectUrl"),
              "an admin gets the install and connect links", github)
else:
    ev.expect(github.get("error", {}).get("code") == "forbidden"
              and "admin" in github.get("error", {}).get("recovery", ""),
              "a member is told an admin connects GitHub", github)


def setup_events():
    if not RECEIVER_LOG or not os.path.exists(RECEIVER_LOG):
        return []
    events = []
    for line in open(RECEIVER_LOG):
        body = json.loads(json.loads(line).get("body") or "{}")
        if body.get("name") == "setup.updated":
            events.append(body)
    return events


# 3. Both event paths can hear setup.updated.
if RECEIVER:
    hook = ev.call("update", path=f"webhook?url={RECEIVER}/setup-readiness&events=thread.updated,setup.updated",
                   body="Bearer live-eval")
    ev.expect(not hook["isError"], "the webhook subscribes to setup.updated", hook)
    listed = ev.mcp.rpc("events/list", {})
    names = [event.get("name") for event in (listed.get("result") or listed).get("events", [])]
    ev.expect("setup.updated" in names, "MCP Events offers setup.updated", names)
    secret = "whsec_" + base64.b64encode(os.urandom(32)).decode()
    subscribed = ev.mcp.rpc("events/subscribe", {
        "name": "setup.updated",
        "delivery": {"mode": "webhook", "url": f"{RECEIVER}/setup-readiness-events", "secret": secret},
    })
    ev.expect("error" not in subscribed, "an MCP Events host subscribes to setup.updated", subscribed)

# 4. Coding work before the subscription: the thread blocks and says how to connect in chat.
thread = THREAD_ID
if THREAD and not THREAD_ID:
    ask = ev.call("create", path=f"discovery?key={ev.key('ask')}",
                  body="Please start a delivery thread: change the homepage heading of our app to 'Hello Setup'.")
    done = ev.wait_discovery(ask["invocationId"])
    print("Chief:", json.dumps(done.get("result"))[:800])
    listed = ev.call("read", path="threads").get("result") or []
    if not listed:
        proposed = re.findall(UUID, json.dumps(ev.call("read", path="knowledge?standing=proposed")))
        ev.expect(bool(proposed), "Chief proposed a scope to accept", None)
        decided = ev.call("update", path=f"knowledge/{proposed[0]}/decision?key={ev.key('accept')}",
                          body="accept\n\nLooks right.")
        ev.expect(not decided["isError"], "the person accepts the scope", decided)
        go = ev.call("message", path=f"discovery/{ask['invocationId']}?key={ev.key('go')}",
                     body="The scope is accepted. Start the delivery thread now.")
        ev.wait_discovery(go.get("invocationId", ask["invocationId"]))
        listed = ev.call("read", path="threads").get("result") or []
    ev.expect(bool(listed), "a delivery thread started", None)
    thread = listed[0]["id"] if listed else None
    if thread:
        blocked = ev.wait(f"threads/{thread}", lambda r: ((r.get("attention") or {}).get("waitingFor") or {})
                          .get("kind") in ("coding_subscription", "question") or r.get("state") in ("failed", "completed"))
        attention = json.dumps(blocked.get("attention"))
        print("Thread waits for:", attention[:600])
        waiting_for = (blocked.get("attention") or {}).get("waitingFor") or {}
        if waiting_for.get("kind") == "coding_subscription":
            ev.expect("providers/subscription" in attention, "the blocked thread names the in-chat sign-in", attention)

# 5. In-chat sign-in; Studio tells the agent when it finishes.
if SIGN_IN:
    seen = len(setup_events())
    start = ev.call("update", path="providers/subscription", body=SIGN_IN)
    ev.expect(not start["isError"], f"the {SIGN_IN} sign-in starts", start)
    attempt = start.get("attemptId")
    print("Open:", start.get("authorizationUrl"), "| code:", start.get("userCode") or "paste below")
    if start.get("codeEntry"):
        code_file = os.path.join(tempfile.gettempdir(), f"setup-readiness-{attempt}.code")
        print("Write the code from the sign-in page to:", code_file)
        deadline = time.time() + 600
        while not os.path.exists(code_file) and time.time() < deadline:
            time.sleep(3)
        code = open(code_file).read().strip() if os.path.exists(code_file) else ""
        sent = ev.call("update", path=f"providers/subscription/code?attempt={attempt}", body=code)
        ev.expect(not sent["isError"], "the pasted code is accepted", sent)
    settled = ev.wait(f"providers/subscription/{attempt}", lambda r: r.get("status") != "pending", timeout=600)
    ev.expect(settled.get("status") == "connected", "the sign-in connects", settled)
    ev.expect(ev.call("read", path="source").get("codingSubscription") is True, "read source shows the subscription")
    if RECEIVER_LOG:
        time.sleep(5)
        new = [e for e in setup_events()[seen:] if e["data"].get("step") == "codingSubscription"]
        ev.expect(any(e["data"].get("ok") for e in new), "Studio posted setup.updated without being told", new)

# 6. The blocked thread resumes on its own, logged in.
if thread and SIGN_IN:
    resumed = ev.wait(f"threads/{thread}", lambda r: r.get("state") in ("running", "queued", "completed")
                      or "Not logged in" in json.dumps(r.get("attention")), timeout=600)
    ev.expect(resumed.get("state") in ("running", "queued", "completed"), "the thread resumes by itself", resumed.get("attention"))
    final = ev.wait_thread(thread)
    ev.expect("Not logged in" not in json.dumps(final.get("attention")),
              "its coding session has the new subscription", final.get("attention"))
    print("Thread now:", final.get("state"), json.dumps(final.get("attention"))[:400])
