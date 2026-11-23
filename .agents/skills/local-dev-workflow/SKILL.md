---
name: local-dev-workflow
description: >-
  Not for Supabuild delivery sandboxes or Chief's workspace, where Supabuild
  already runs this loop. Use in a developer's own Claude Code, Codex or other
  agent session on an oss-system branch, at session start and whenever a
  larger feature is built locally outside Supabuild delivery. Connects the
  team's Supabuild over MCP, checks for overlapping work and joins the idea's
  thread before any code, pulls the guidance and terms it must follow, saves
  lessons, design choices and screenshots as they happen, and closes out by
  raising the pushed branch as a change on that thread with evidence attached.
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
thread: <thread link, or none>
change: <change link once raised, or none>
media: <yes or no, once the developer answered>
started: <YYYY-MM-DD>

## Lessons
- [ ] unsaved: <symptom> → <fix>
- [x] saved: <document link>

## Media
- <mediaId> <caption> (thread, evidence, before)

## Close-out
- [ ] Branch pushed and raised as a change on the thread
- [ ] Evidence attached to the change
- [ ] Lessons saved
- [ ] Stale terms or decisions flagged
```

On an instance without threads to join (see the fallback in step 1), the work file
records `claim:` and `claim-path:` instead of `thread:`, and close-out adds
"Claim released or refreshed".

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
4. If a work file exists, resume it: read its thread (`read threads/<threadId>`) to see
   what changed since, join it again if this is a new session on another branch, and
   pick up any unsaved lessons. With a claim instead, follow
   [claims](references/claims.md#refresh).

## 1. Find the idea's thread and join it, before any code

Look for the same idea, using the developer's words and the team's terms for it:

- **Threads:** `read threads?q=<words>` (every word must match the title or brief;
  try the team's term and the developer's words), then `read threads/<threadId>` for a
  likely match. Its `involved` lists the members and the local sessions on it.
- **Open changes:** `read changes?state=available,pending,held`.
- **Open proposals:** `read decisions` and `search knowledge?q=<words>` (proposed
  standing).

Then:

- **Someone is actively on it** (a delivery working on the thread, another local
  session on it, or an open change for the idea): tell the developer who and where,
  with the link, and stop until they say to go ahead together or to drop it.
- **A thread matches:** offer to join it. With the developer's yes,
  `create threads/<threadId>/participants?key=<key>&repository=<repository>&branch=<branch>`
  with one line on what this session works on as body. Record the thread's link in the
  work file's `thread:` line. Then see what teammates already showed on it
  ([media](references/media.md#what-teammates-already-showed)).
- **Nothing matches:** offer to ask Chief to open a thread for the idea. With the
  developer's yes, `create discovery?key=<key>` with a body that asks Chief to open a
  thread for the idea with no delivery sandbox, because it is being built in a local
  session on this repository and branch. Then find that thread with
  `read threads?q=<words>`, join it as above and record it. If Chief answers that it
  can only start a thread with delivery, do not ask it to start delivery: offer a
  claim note instead, as in the fallback below.

Do not open a thread any other way. The accepted decision "A thread is a record of
one idea; its artifacts are what it produced, and its delivery sandboxes are separate
resources" (document `6cbd22ee-6f6e-4f16-aa7b-637f4579647c`,
`decisions/a-thread-is-a-record-and-artifacts-are-what-it-produced.md`) is current
guidance: a thread is a record of one idea, started from Chief; it is not an agent.
Delivery runs in a delivery sandbox. Work done elsewhere links to the idea's thread as
a change raised for merge. Joining adds no authority and starts no delivery.

**Fallback: claim notes.** If the instance answers `read threads?q=` or
`create threads/<threadId>/participants` with `not_found` or `method_not_allowed`, it
is older than local joins: check live claim notes as
[claims](references/claims.md#find) says, and offer a claim note instead of joining
([claims](references/claims.md#shape)).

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

**With a thread, everything goes on it.** When the work file has `thread:`, publish every
lesson, result note and decision proposal with that thread:
`create knowledge/<path>?key=<key>&thread=<threadId>`. It then shows in the thread's
artifacts and on its timeline, with its type and standing. A note published without it
can still be put on the thread: `create threads/<threadId>/knowledge?key=<key>&document=<documentId>`.
Every Discovery ask from this session names the thread (its title and link), so Chief
works in its context. Chief cannot put documents on a thread itself: when the ask's result
lists documents in `published`, put each on the thread with
`create threads/<threadId>/knowledge?key=<key>&document=<documentId>`.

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
- **Media as you go.** After a screenshot or short recording that shows a working
  state, put it on the thread: `create media?key=media-<slug>&type=<type>&size=<size>&sha256=<sha256>&target=thread:<threadId>`
  with a caption, then `curl --upload-file` to the link it returns, then record the item
  in the work file's `## Media` ([media](references/media.md#as-you-go)). Ask the developer
  once, "Share screenshots on the thread as we go?"; one yes covers the session. One item
  per meaningful state, not every frame.
- Write nothing to Supabuild without the developer's go-ahead for that kind of write
  in this session. One yes to "save lessons as we go" covers later lessons.

## 4. Close out

1. **Push the branch to Our Git, never GitHub.** Follow [pre-pr](../pre-pr/SKILL.md),
   then push to the Foundry remote (`origin`). Do not open a GitHub pull request or
   push to a GitHub remote for this repository.
2. **Raise it as a change on the thread:**
   `create threads/<threadId>/changes?key=<key>&repository=<repositoryId>&branch=<branch>&head=<headSha>`,
   with the repository's id from `read source` and the pushed commit as `head`. Add
   `&title=<one line>` with the change's title (what it does, in a few words); an
   instance that refuses `title` as unknown takes the raise without it, under a new key. A refusal's
   `recovery` names the next step (for example, merge the base and push again).
   Raising the same branch again with a new head updates the same change.
   Record the change's link in the work file's `change:` line and give it to the
   developer; a person with Merge Git approves it.
3. **Attach evidence to the change:** the final state, plus a before/after pair for a UI
   change, with `create media/<mediaId>/attachments?key=<key>&target=change:<changeId>`.
   It reuses the items already on the thread and uploads nothing again
   ([media](references/media.md#evidence-on-the-change-at-close-out)).
4. **Save any lessons** still marked unsaved.
5. **Flag stale guidance:** if a term or accepted decision no longer matches the code,
   tell the developer and offer a concern note ([notes](references/notes.md#concern)).
6. A short result note is optional ([notes](references/notes.md#result)); the change
   on the thread already shows what came of the work. Publish it with the thread.
7. With a claim instead of a thread, release or refresh it
   ([claims](references/claims.md#release)).
8. Tick the close-out items. Give the developer the links.
