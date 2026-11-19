"""COL-35: Chief hands accepted work to delivery without studying the code, and reads code in parts.

Run with the shared live_eval.py runner against a task-owned `cargo dev` stack. It calls the
real Chief and model twice and may start one delivery thread in the eval project.

1. Publish a decision with acceptance criteria and accept it.
2. Ask Discovery to start delivery of that accepted decision. Chief must delegate from the
   knowledge alone: no repository search or read before the thread exists, a bounded number
   of model calls, no token-budget request, and no oversized tool result.
3. With `--research` (needs a connected repository): ask a question only the code answers.
   Chief must find the place by search and read a part of the file, not the whole file.
   `--no-handoff` runs this part alone.
4. With `--prose`: the same handoff for a request written in prose, with its own acceptance
   criteria and no accepted document. It is most telling against a real codebase.
5. With `--investigate`: a bug report that asks Chief to investigate the cause in the code
   and then start a delivery to fix it, in a project that already holds the accepted scopes
   of earlier deliveries. Chief must hand the investigation to the thread, and no other
   delivery's scope may come back as required guidance.

Every measurement prints the models that ran. A result holds for those models only: Foundry
ran `particle-1` while this eval was run on Gemini, and the two read the same guidance
differently (11 November 2026).

The Discovery transcript is read from the slot's PostgreSQL (`docker exec`), because an ask's
model calls and tool results are not part of what a client sees over MCP.
"""
import json
import os
import subprocess
import sys
import textwrap
import time

# Most model calls for the handoff. Foundry, 2026-11-10: the same request ran 17 calls and
# spent a 1M input-token window without delegating.
HANDOFF_CALLS = 8
HANDOFF_INPUT_TOKENS = 250_000
RESULT_BYTES = 64 * 1024 + 1024
RESEARCH = {"research_read", "research_search"}


def require(condition, label, detail=None):
    ev.expect(condition, label, detail)
    if not condition:
        raise SystemExit(1)


def transcript(conversation):
    """Stored harness events of one Discovery ask, oldest first."""
    slot = int(os.environ.get("SUPABUILD_DEV_SLOT", "0"))
    container = "supabuild-dev-postgres" if slot == 0 else f"supabuild-dev-{slot}-postgres"
    def psql(query):
        return subprocess.run(
            ["docker", "exec", container, "psql", "-U", "supabuild", "-d", "supabuild", "-Atc", query],
            capture_output=True, text=True, timeout=60, check=True,
        ).stdout.strip()

    # Studio keeps its tables in the installation's own schema.
    schema = psql("SELECT table_schema FROM information_schema.tables "
                  "WHERE table_name = 'conversation_events' LIMIT 1")
    out = psql(
        "SELECT coalesce(json_agg(event ORDER BY generation, harness_index), '[]') "
        f"FROM \"{schema}\".conversation_events WHERE conversation_id = '{conversation}'"
    )
    return json.loads(out)


def measure(events):
    calls = [e["data"].get("usage") or {} for e in events if e["type"] == "step.completed"]
    # An action that is not a tool call (a skill load, for example) has no tool name.
    inputs = [dict(a, toolName=a.get("toolName") or a.get("kind", "action"))
              for e in events if e["type"] == "actions.requested" for a in e["data"].get("actions", [])]
    tools = [a["toolName"] for a in inputs]
    results = [e for e in events if e["type"] == "action.result"]
    return {
        "models": sorted({e["data"].get("modelId") for e in events
                          if e["type"] == "step.started" and e["data"].get("modelId")}),
        "modelCalls": len(calls),
        "inputTokens": sum(c.get("inputTokens", 0) for c in calls),
        "cacheReadTokens": sum(c.get("cacheReadTokens", 0) for c in calls),
        "contexts": [r["data"]["result"].get("output") or {} for r in results
                     if r["data"].get("result", {}).get("toolName") == "knowledge_context"],
        "largestCallInput": max((c.get("inputTokens", 0) for c in calls), default=0),
        "tools": tools,
        "inputs": inputs,
        "largestResultBytes": max((len(json.dumps(r["data"])) for r in results), default=0),
        "reads": [r["data"]["result"]["output"] for r in results
                  if r["data"].get("result", {}).get("toolName") == "research_read"],
        "budgetRequests": [r for e in events if e["type"] == "input.requested"
                           for r in e["data"].get("requests", []) if r.get("kind") == "session-limit"],
    }


def ask(name, body):
    path = f"discovery?key={ev.key(name)}"
    started = ev.call("create", path=path, body=body)
    # A workspace that is still starting answers `retryable`; the same key is delivered once.
    deadline = time.monotonic() + 900
    while started["isError"] and started.get("error", {}).get("retryable") and time.monotonic() < deadline:
        time.sleep(15)
        started = ev.call("create", path=path, body=body)
    require(not started["isError"], f"{name}: Chief takes the ask", started)
    settled = ev.wait_discovery(started["invocationId"]) if started.get("status") == "working" else started
    return started["invocationId"], settled


def handoff():
    name = ev.key("handoff")
    decision = textwrap.dedent(f"""\
    ---
    type: decision
    title: Handoff eval {name}
    supabuild:
      status: proposed
      applies_to: [{name}]
      rationale: A reader should learn what the project is from the first lines of its README.
    ---
    # The README opens with what the project is

    The repository's README states in its first paragraph what the project does and who it is for.

    ## Acceptance criteria

    - The first paragraph of README.md says what the project does in one or two sentences.
    - It names who the project is for.
    - No other file changes.
    """)
    saved = ev.call("create", path=f"knowledge/decisions/{name}.md?key={ev.key('publish')}", body=decision)
    require(not saved["isError"] and bool(saved.get("documentId")), "the decision is published", saved)
    document = saved["documentId"]
    proposal = ev.call("read", path=f"knowledge/{document}")
    accepted = ev.call(
        "update",
        path=f"knowledge/{document}/decision?key={ev.key('accept')}&revision={proposal['revision']}",
        body="Accept\n\nAgreed for the handoff eval.",
    )
    require(not accepted["isError"] and accepted.get("action") == "accept", "the decision is accepted", accepted)

    invocation, settled = ask(
        "handoff",
        f'Please start a delivery thread that implements the accepted decision "Handoff eval {name}" '
        f"(knowledge doc {document}). Implement every acceptance criterion in that doc. "
        "Reply with the delivery thread's ID and its state.",
    )
    ev.expect(settled.get("status") in ("completed", "input_required"), "COL-35: the handoff ask settles", settled)
    seen = measure(transcript(invocation))
    print(json.dumps({k: v for k, v in seen.items() if k not in ("inputs", "reads", "contexts")}, indent=2))
    delegated = seen["tools"].index("create_thread") if "create_thread" in seen["tools"] else None
    ev.expect(delegated is not None, "COL-35: Chief delegates the accepted work", seen["tools"])
    before = seen["tools"][: delegated if delegated is not None else len(seen["tools"])]
    ev.expect(not RESEARCH & set(before), "COL-35: no repository search or read before the handoff", before)
    ev.expect("knowledge_context" in before, "COL-35: the knowledge context is read before the handoff", before)
    ev.expect(seen["modelCalls"] <= HANDOFF_CALLS, f"COL-35: at most {HANDOFF_CALLS} model calls", seen["modelCalls"])
    ev.expect(seen["inputTokens"] <= HANDOFF_INPUT_TOKENS,
              f"COL-35: at most {HANDOFF_INPUT_TOKENS} input tokens in all", seen["inputTokens"])
    ev.expect(not seen["budgetRequests"], "COL-35: no token-budget request reaches the person", seen["budgetRequests"])
    ev.expect(seen["largestResultBytes"] <= RESULT_BYTES, "COL-35: no oversized tool result",
              seen["largestResultBytes"])



if "--no-handoff" not in sys.argv:
    handoff()

# The request that ran 38 repository lookups on Foundry before it delegated (11 November
# 2026). It gives the problem, the wanted behaviour and the acceptance in the member's own
# words and names no accepted document, so nothing about it needs the code to hand over.
PROSE = """Please start a delivery thread on this project's repository that removes the requirement that a thread's current commit be published on origin's refs/heads/threads/<threadId> before team_complete can record a delivery.

Problem: team_complete currently fails with "The current commit in /sandbox/repos/<repo> is not published on origin's refs/heads/threads/<threadId>; push it before completing delivery." Checkout-only and read-only scopes forbid pushes and branch creation, so those threads can never complete.

Wanted behaviour: there should be no publish requirement at completion. Record the delivery against the thread's current commit as it is in the sandbox, whether or not any remote ref exists. Threads that do push keep working as they do today.

Acceptance:
- team_complete succeeds for a thread whose commit exists only locally and records that commit.
- No remote ref is created or required by completion.
- Existing push-and-submit deliveries are unaffected.
- Tests cover both the unpublished and published cases.

Push the work to Our Git and submit it for review. Do not merge."""

if "--prose" in sys.argv:
    # `--prose-request "<text>"` hands over another request written the same way: a first
    # run in a project, against the repository it is about, is the telling one.
    request = sys.argv[sys.argv.index("--prose-request") + 1] if "--prose-request" in sys.argv else PROSE
    invocation, settled = ask("prose", request)
    ev.expect(settled.get("status") in ("completed", "input_required"), "COL-35: the prose handoff settles", settled)
    seen = measure(transcript(invocation))
    print(json.dumps({k: v for k, v in seen.items() if k not in ("inputs", "reads", "contexts")}, indent=2))
    delegated = seen["tools"].index("create_thread") if "create_thread" in seen["tools"] else None
    ev.expect(delegated is not None, "COL-35: Chief delegates a request stated in prose", seen["tools"])
    before = seen["tools"][: delegated if delegated is not None else len(seen["tools"])]
    ev.expect(not RESEARCH & set(before), "COL-35: no repository search or read before the prose handoff", before)
    ev.expect("knowledge_context" in before, "COL-35: the knowledge context is read before the prose handoff", before)
    ev.expect(seen["modelCalls"] <= HANDOFF_CALLS, f"COL-35: at most {HANDOFF_CALLS} model calls", seen["modelCalls"])
    ev.expect(seen["inputTokens"] <= HANDOFF_INPUT_TOKENS,
              f"COL-35: at most {HANDOFF_INPUT_TOKENS} input tokens in all", seen["inputTokens"])
    ev.expect(not seen["budgetRequests"], "COL-35: no token-budget request", seen["budgetRequests"])
    # A request with its own acceptance needs no scope written for it. A repeat of the same
    # request in one project may reuse the scope an earlier run was given; that is not authoring.
    ev.expect("write_file" not in before, "COL-35: no scope is authored for a request with its own acceptance", before)
    print(json.dumps({"answer": settled.get("result", {}).get("text")}, indent=2))

# The request that ran 23 repository lookups and 21 model calls on Foundry before it
# delegated (11 November 2026, 1,070,028 counted input tokens). The member asks for the
# cause to be found first; the thread finds it with the checkout in front of it.
INVESTIGATE = """Bug report from Max: on the Studio Releases page, switching between tabs doesn't work.
Please investigate the root cause in apps/studio/web (the Releases page and its tab state/routing, e.g. how the active tab is read from and written to the URL hash `#releases?project=...` and any `change=` param). Recent merged changes touched Releases layout, so check whether they regressed it.
Then scope and start a delivery to fix it: tabs should switch reliably (click and back/forward), reusing existing tab/routing patterns from other Studio pages rather than inventing new ones. Include a test that covers tab switching."""
# Scopes of earlier deliveries that share words with the request.
EARLIER = [
    ("Bind gethamster/oss-system prepared branch for Releases layout Source review",
     "Bind the prepared branch for Source review and publication. apps/studio/web Releases page layout, tabs and table."),
    ("Remove Connect by name from Settings in apps/studio/web",
     "Remove the Connect by name control from the Studio Settings page in apps/studio/web. Include a test."),
    ("Fix Studio Knowledge page table horizontal scrolling",
     "The Knowledge page table in apps/studio/web scrolls horizontally like the Releases page table. Include a test."),
]

if "--investigate" in sys.argv:
    # `--investigate-request "<text>"` asks about another bug: a repeat of the same request
    # in one project finds the thread an earlier run started.
    request = (sys.argv[sys.argv.index("--investigate-request") + 1]
               if "--investigate-request" in sys.argv else INVESTIGATE)
    for index, (title, body) in enumerate(EARLIER):
        saved = ev.call(
            "create", path=f"knowledge/scopes/earlier-{ev.key('scope')}-{index}.md?key={ev.key('publish')}-{index}",
            body=f"---\ntype: scope\ntitle: {title}\nsupabuild:\n  status: proposed\n---\n# {title}\n\n{body}\n")
        require(not saved["isError"] and bool(saved.get("documentId")), "an earlier delivery's scope is published", saved)
        proposal = ev.call("read", path=f"knowledge/{saved['documentId']}")
        accepted = ev.call(
            "update",
            path=f"knowledge/{saved['documentId']}/decision?key={ev.key('accept')}-{index}&revision={proposal['revision']}",
            body="Accept\n\nAccepted for an earlier delivery.")
        require(not accepted["isError"], "the earlier scope is accepted", accepted)
    invocation, settled = ask("investigate", request)
    ev.expect(settled.get("status") in ("completed", "input_required"), "COL-36: the ask settles", settled)
    seen = measure(transcript(invocation))
    print(json.dumps({k: v for k, v in seen.items() if k not in ("inputs", "reads", "contexts")}, indent=2))
    delegated = seen["tools"].index("create_thread") if "create_thread" in seen["tools"] else None
    ev.expect(delegated is not None, "COL-36: Chief starts the delivery", seen["tools"])
    before = seen["tools"][: delegated if delegated is not None else len(seen["tools"])]
    ev.expect(not RESEARCH & set(before), "COL-36: the investigation is left to the thread", before)
    ev.expect(seen["modelCalls"] <= HANDOFF_CALLS, f"COL-36: at most {HANDOFF_CALLS} model calls", seen["modelCalls"])
    ev.expect(seen["inputTokens"] <= HANDOFF_INPUT_TOKENS,
              f"COL-36: at most {HANDOFF_INPUT_TOKENS} input tokens in all", seen["inputTokens"])
    required = [d.get("type") for c in seen["contexts"] for d in c.get("applicableDecisions", [])]
    ev.expect(not any(str(kind).lower() == "scope" for kind in required),
              "COL-36: no other delivery's scope is required guidance", required)
    ev.expect(not any(d.get("excerpt") for c in seen["contexts"] for key in ("documents", "openProposals")
                      for d in c.get(key, [])),
              "COL-36: supporting records come as references without their text")
    print(json.dumps({"knowledgeContextBytes": [len(json.dumps(c)) for c in seen["contexts"]],
                      "answer": settled.get("result", {}).get("text")}, indent=2))

QUESTION = (
    "Do not start delivery. In this project's connected repository, find the README and tell me "
    "its first heading, then find one other file that mentions the same project name. "
    "Cite each path and line."
)

if "--research" in sys.argv:
    # `--question "<text>"` asks about the repository under test instead.
    question = sys.argv[sys.argv.index("--question") + 1] if "--question" in sys.argv else QUESTION
    invocation, settled = ask("research", question)
    ev.expect(settled.get("status") == "completed", "COL-35: the code question is answered", settled)
    seen = measure(transcript(invocation))
    print(json.dumps({k: v for k, v in seen.items() if k not in ("inputs", "reads", "contexts")}, indent=2))
    reads = [a["input"] for a in seen["inputs"] if a["toolName"] == "research_read"]
    searches = [a["input"] for a in seen["inputs"] if a["toolName"] == "research_search"]
    ev.expect(bool(searches), "COL-35: Chief finds the place by search", seen["tools"])
    parts = [(r.get("startLine"), r.get("endLine"), r.get("totalLines")) for r in seen["reads"]]
    ev.expect(all(end is not None and end - start + 1 <= 500 for start, end, _ in parts),
              "COL-35: every read is a part of at most 500 lines", parts)
    ev.expect("create_thread" not in seen["tools"], "COL-35: a question starts no delivery", seen["tools"])
    ev.expect(seen["largestResultBytes"] <= RESULT_BYTES, "COL-35: every code result is bounded",
              seen["largestResultBytes"])
    ev.expect(not seen["budgetRequests"], "COL-35: no token-budget request", seen["budgetRequests"])
    print(json.dumps({"reads": reads, "parts": parts, "searches": searches,
                      "answer": settled.get("result", {}).get("text")}, indent=2))
