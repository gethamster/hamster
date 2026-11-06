"""A person asks their agent to accept knowledge it saved, on a plain host like Grok.

1. Save a scope with its lifecycle written at the top level (the shape models get wrong).
2. It reads back proposed, not reference.
3. "Accept" through update knowledge/<id>/decision accepts it; a retry replays.
4. Asking again is unchanged; reject retires accepted guidance.
5. Optional (`--discovery`): Discovery proposes a scope from a request, then the person
   accepts it the same way. This calls the real Discovery agent and model.
"""
import sys

CONTENT = """---
type: scope
title: Live eval dependency preparation
status: proposed
applies_to: [live-eval]
---
# Live eval dependency preparation

Prepare a delivery thread's dependencies before the agent starts.
"""


def standing(document_id):
    read = ev.call("read", path=f"knowledge/{document_id}")
    return read.get("document", {}).get("standing"), read


def decide(document_id, words, key):
    return ev.call("update", path=f"knowledge/{document_id}/decision?key={ev.key(key)}", body=words)


tools = ev.mcp.tools()
ev.expect({"create", "read", "update"} <= set(tools), "the host lists the path tools", tools)

saved = ev.call("create", path=f"knowledge/scope/{ev.key('scope')}.md?key={ev.key('save')}", body=CONTENT)
ev.expect(not saved["isError"], "the scope saves", saved)
document = saved.get("documentId")
now, read = standing(document)
ev.expect(now == "proposed", "a top-level status lands as proposed", read)

path = f"knowledge/{document}/decision?key={ev.key('accept')}"
accepted = ev.call("update", path=path, body="Accept\n\nAgreed in the live eval.")
ev.expect(not accepted["isError"] and accepted.get("action") == "accept", "accept is recorded", accepted)
replayed = ev.call("update", path=path, body="Accept\n\nAgreed in the live eval.")
ev.expect(replayed.get("replayed") is True, "a retry with the same key replays", replayed)
now, read = standing(document)
ev.expect(now == "accepted", "the scope is accepted", read)

again = decide(document, "accept", "again")
ev.expect(again.get("unchanged") is True, "accepting again changes nothing", again)
retired = decide(document, "reject", "reject")
ev.expect(retired.get("action") == "retire", "rejecting accepted guidance retires it", retired)

if "--discovery" in sys.argv:
    ask = ev.call(
        "create",
        path=f"discovery?key={ev.key('ask')}",
        body="Save this as a proposed scope: delivery threads cache package downloads between runs. "
        "Do not start delivery. Reply with the document id.",
    )
    ev.expect(not ask["isError"], "Discovery takes the ask", ask)
    settled = ev.wait_discovery(ask["invocationId"]) if ask.get("status") == "working" else ask
    ev.expect(settled.get("status") == "completed", "Discovery finishes", settled)
    found = ev.call("search", path="knowledge?q=cache%20package%20downloads&standing=proposed")
    results = found.get("results") or []
    ev.expect(bool(results), "Discovery's proposal is findable", found)
    if results:
        proposal = results[0]["id"]
        decided = decide(proposal, "approve", "discovery-accept")
        ev.expect(decided.get("action") == "accept", "the person accepts Discovery's proposal", decided)
        now, read = standing(proposal)
        ev.expect(now == "accepted", "Discovery's proposal is accepted", read)
