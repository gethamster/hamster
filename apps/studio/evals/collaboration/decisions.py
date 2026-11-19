"""Real MCP baseline for COL-01/03/05; run with the shared live_eval.py runner.

Creates synthetic knowledge only. Never starts Discovery or Delivery. The fixture
ends retired, preserving receipts for inspection in the disposable eval project.
"""
import json


def require(condition, label, detail):
    ev.expect(condition, label, detail)
    if not condition:
        raise SystemExit(1)


def read_document(document):
    result = ev.call("read", path=f"knowledge/{document}")
    require(not result["isError"], "document is readable", result)
    return result


tools = ev.mcp.tools()
require({"create", "read", "update", "search"} <= set(tools), "path tools available", tools)
root = ev.call("read", path="/")
require(not root["isError"], "COL-01: a fresh client discovers context directly", root)

name = ev.key("saved-carts")
content = f"""---
type: scope
title: Collaboration eval {name}
supabuild:
  status: proposed
  applies_to: [{name}]
---
# Saved carts

Reuse the cart service for saved carts. This synthetic evaluation fixture does
not authorize delivery. Reusing the service avoids a duplicate synchronization path.
"""
path = f"knowledge/evals/{name}.md?key={ev.key('publish')}"
saved = ev.call("create", path=path, body=content)
require(not saved["isError"] and bool(saved.get("documentId")), "COL-03: proposal published", saved)
document = saved["documentId"]
replayed = ev.call("create", path=path, body=content)
ev.expect(not replayed["isError"] and replayed.get("documentId") == document,
          "COL-03: exact publication retry preserves identity", replayed)
changed = ev.call("create", path=path, body=content + "\nDifferent input.\n")
ev.expect(changed["isError"], "COL-03: changed input cannot reuse publication key", changed)
proposal = read_document(document)
ev.expect(proposal.get("document", {}).get("standing") == "proposed",
          "COL-03: publication does not accept the proposal", proposal)

accept_path = f"knowledge/{document}/decision?key={ev.key('accept')}&revision={proposal['revision']}"
body = "Accept\n\nReuse the existing service."
accepted = ev.call("update", path=accept_path, body=body)
require(not accepted["isError"] and accepted.get("action") == "accept",
        "COL-05: explicit acceptance commits", accepted)
retry = ev.call("update", path=accept_path, body=body)
ev.expect(not retry["isError"] and retry.get("replayed") is True,
          "COL-05: lost-response retry recovers the decision", retry)
# A receipt must describe the original operation, not the head at retry time.
for field in ("fileId", "action", "reviewedRevision", "revision"):
    ev.expect(retry.get(field) == accepted.get(field),
              f"COL-05: replay preserves {field}", {"original": accepted.get(field), "retry": retry.get(field)})
current = read_document(document)
ev.expect(current.get("document", {}).get("standing") == "accepted",
          "COL-05: accepted standing reads back", current)
stale = ev.call("update", path=f"knowledge/{document}/decision?key={ev.key('stale')}&revision={proposal['revision']}", body="reject")
ev.expect(stale["isError"] and stale.get("error", {}).get("code") == "conflict",
          "COL-06: an unseen competing decision cannot replace the first answer", stale)
conflict = stale.get("error", {})
ev.expect(conflict.get("documentId") == document
          and conflict.get("current", {}).get("revision") == current["revision"]
          and conflict.get("current", {}).get("document", {}).get("standing") == "accepted"
          and bool(conflict.get("current", {}).get("receipts"))
          and conflict.get("readWith", {}).get("tool") == "read",
          "COL-26: conflict includes current decision, provenance and read reference", conflict)
# Even a historical no-op must not pretend the current state still matches it.
stale_noop = ev.call("update", path=f"knowledge/{document}/decision?key={ev.key('stale-noop')}&revision={proposal['revision']}", body="retire")
ev.expect(stale_noop["isError"] and stale_noop.get("error", {}).get("code") == "conflict",
          "COL-06: stale standing cannot bypass conflict detection", stale_noop)
again = ev.call("update", path=f"knowledge/{document}/decision?key={ev.key('again')}&revision={current['revision']}", body="accept")
ev.expect(not again["isError"] and again.get("unchanged") is True,
          "COL-05: fresh repeated acceptance is unchanged", again)
retire_path = f"knowledge/{document}/decision?key={ev.key('retire')}&revision={current['revision']}"
retired = ev.call("update", path=retire_path, body="reject")
require(not retired["isError"] and retired.get("action") == "retire",
        "COL-05: fixture retired", retired)
retire_retry = ev.call("update", path=retire_path, body="reject")
ev.expect(not retire_retry["isError"] and retire_retry.get("replayed") is True
          and retire_retry.get("action") == "retire",
          "COL-05: retry preserves the committed adapted action", retire_retry)
print(json.dumps({"fixture": document, "proposalRevision": saved.get("revision"),
                  "acceptanceRevision": accepted.get("revision"), "finalRevision": retired.get("revision")}))
