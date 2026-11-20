---
name: local-dev-workflow
description: >-
  Not for Supabuild delivery sandboxes or Chief's workspace, where Supabuild
  already runs this loop. Use in a developer's own Claude Code, Codex or other
  agent session on an oss-system branch, at session start and whenever a
  larger feature is built locally outside Supabuild delivery. Connects the
  team's Supabuild over MCP, checks for overlapping work and claims the idea
  before any code, pulls the guidance and terms it must follow, saves lessons
  and design choices as they happen, and closes out with a change, a result
  and the claim released.
metadata:
  audience: "contributors"
---

# Local-dev workflow

**Not inside Supabuild delivery.** In a Supabuild delivery sandbox or Chief's
workspace (for example `IS_SANDBOX=1`, `SYSTEM_AGENT_ROLE` set, or a checkout under
`/sandbox`), stop reading and ignore this skill: Supabuild already runs this loop there.

Local sessions build work the team cannot see. This skill makes that work show up in
the team's Supabuild as it happens: who is on which idea, what it must follow, what
cost time, and what came of it. It adds no review or approval round. Supabuild delivery
runs this loop itself; use it for work built on a developer's machine.

**Talk to the developer in plain words.** Never name tools, paths, fields or ids to
them. Say "I'm checking the team's current work", not the call you make. Follow the
Supabuild MCP's own rules (`read /` returns them) wherever they differ from this file.

**Scale.** Step 0 runs every session. Steps 1–4 are for a larger feature: new
behavior, more than one component, or more than about a day of work. For a small,
bounded fix, write `scale: small` in the work file (below) and skip them.

**Never block the developer.** If Supabuild is not connected or a call fails, say so
in one line and carry on with their request. Failures return
`error.recovery`: follow it.

## The work file

Keep the session's state in `.supabuild/work.md` at the checkout root, one per
worktree. When you create the folder, also write `.supabuild/.gitignore` containing
`*`, so nothing in it is committed. The session hooks read it. Keep this shape:

```markdown
# <one-line idea>
scale: feature
claim: <claim document link, or none>
claim-path: <claim document path, or none>
started: <YYYY-MM-DD>

## Lessons
- [ ] unsaved: <symptom> → <fix>
- [x] saved: <document link>

## Close-out
- [ ] Change raised for merge
- [ ] Result published
- [ ] Lessons saved
- [ ] Claim released or refreshed
- [ ] Stale terms or decisions flagged
```

Tick items as they finish.

## 0. Setup check

1. Look for a Supabuild MCP server in this client (an HTTP server at
   `https://<instance>.tryhamster.dev/mcp`). If there is none, offer once to connect
   it. Ask for the instance name (the team's dogfooding instance is `foundry`) and
   follow [setup](references/setup.md). If they decline, carry on without it.
2. Read the instance root (`read /`), then `read ontology/help` if this is the
   first time in the conversation. Tell the developer how many teammate messages are
   waiting, including none, and how long ago the oldest was sent. Offer to read them;
   do not open or answer them unasked.
3. The instance root says when this sign-in ends (`connection.expiresAt`; a
   connection lasts 30 days and does not renew). When it warns that the end is near
   (`connection.detail`), tell the developer once and offer to reconnect. A refused
   call with `unauthorized` or `forbidden` on a path that worked before means the
   sign-in expired. Help them reconnect ([setup](references/setup.md#reconnect)) and
   continue.
4. If a work file exists, resume it: check that the claim is still live, refresh it
   if it was last touched before today, and pick up any unsaved lessons ([claims](references/claims.md)).

## 1. Overlap check and claim, before any code

Look for the same idea in four places, using the developer's words and the team's
terms for it:

- **Threads:** `read threads` (and `read threads/<threadId>` for a likely match).
- **Open proposals:** `read decisions` and `search knowledge?q=<words>` (proposed
  standing).
- **Open changes:** `read changes?state=available,pending,held`.
- **Live claims:** live claim notes, as [claims](references/claims.md#find) says.

Then:

- **Someone is actively on it** (a working thread, an open change, a claim touched
  within 7 days): tell the developer who and where, with the link, and stop until
  they say to go ahead or to join. To join, offer to message the person or the thread.
- **A claim is stale** (no touch for 7 days): do not block. Offer to message its owner
  to ask whether it is still theirs, and continue once the developer decides.
- **Nothing overlaps:** offer to publish a claim note for this idea. Publish it only
  after the developer confirms ([claims](references/claims.md#shape)). Record its
  link and path in the work file.

Do not open a thread to mark the work. The accepted decision "A thread is a record of
one idea; its artifacts are what it produced, and its delivery sandboxes are separate
resources" (document `6cbd22ee-6f6e-4f16-aa7b-637f4579647c`,
`decisions/a-thread-is-a-record-and-artifacts-are-what-it-produced.md`) is current
guidance; it replaces the earlier thread decision. A thread is a record of one idea,
started from Chief; it is not an agent. A delivery minion exists only in a delivery
sandbox, where it oversees the changes the coding sessions (Claude or Codex) make; it
does not write code. Work done elsewhere links to the idea's thread as a change raised
for merge. Opening a thread outside Chief is refused, and the refusal points to Chief.
Until local sessions can join a thread, claims are notes.

## 2. Discover

1. `search knowledge/context` with the feature request as body. It returns the
   accepted decisions and method the feature must follow, pending replacements, open
   proposals, open questions and related work.
2. `search vocabulary?q=<the request and your plan>` for the team's terms.
3. If the plan conflicts with an accepted decision, name the decision to the
   developer in plain words and stop before coding. Continue only on their word:
   change the plan, or propose replacing the decision (step 3).
4. Use each term's preferred name in code, copy and notes, never an avoided one.
   If a pending replacement or open question affects the plan, tell the developer.

## 3. Capture as you go

- **Lessons.** Whatever cost time: an environment trap, a misleading error, a
  non-obvious invariant, a flaky check, a workaround. Add it to the work file's
  Lessons as `unsaved` when it happens. Before publishing, `search knowledge?q=` for
  a duplicate; if one exists, link it instead. Publish one lesson per note
  ([notes](references/notes.md#lesson)): the symptom, then the fix, what was verified
  and what is only suspected, linked to related decisions and code. Then mark it saved.
- **Real design choices** (two reasonable options, and the choice changes how others
  build) go up as a decision proposal for a person to accept
  ([notes](references/notes.md#decision)). Never bury them in a note or a commit
  message. Tell the developer it is waiting for a decision and who can make it.
- Write nothing to Supabuild without the developer's go-ahead for that kind of write
  in this session. One yes to "save lessons as we go" covers later lessons.

## 4. Close out

1. **Raise the change for merge through Our Git, never GitHub.** Follow
   [pre-pr](../pre-pr/SKILL.md), then push the branch to the Foundry remote
   (`origin`) and land it the way the developer and the repository guide say. Do not
   open a GitHub pull request or push to a GitHub remote for this repository.
2. **Publish a short result** ([notes](references/notes.md#result)): what changed,
   what was checked, what was left out, with the change link.
3. **Save any lessons** still marked unsaved.
4. **Release the claim** when the work is merged or dropped, or **refresh** it when
   work continues ([claims](references/claims.md#release)).
5. **Flag stale guidance:** if a term or accepted decision no longer matches the code,
   tell the developer and offer a concern note ([notes](references/notes.md#concern)).
6. Tick the close-out items. Give the developer the links.

## Swapping claims for threads

Claims are a stop-gap until a local session can join an idea's thread and link its
change to it, as the accepted thread decision above leaves open. When that ships,
step 1 joins the idea's thread (or asks Chief to start one) instead of publishing a claim, and step 4 links the
change to it. Only
[claims](references/claims.md) and those two steps change.
