# Notes a local session publishes

First check whether there is anything to publish. Applying an existing rule
to a single case is implementation work, even if someone asks you to record it.
Put it on the change or in a code comment. If you cannot, reply with the wording
and leave shared knowledge untouched.

Before creating a record, search for the question it answers across decisions, scopes, methods, lessons and notes. Read likely matches. Revise the existing record when the audience and scope agree. For a known passage, go straight to its current version. If several records cover the same ground, preserve the clearest identity, useful evidence and release-specific exceptions. Retire redundant records under the applicable permissions once the survivor is effective. Create a new record only for a distinct question or when no existing record is a suitable home.

A genuinely new record is one `create knowledge/<path>?key=<key>` with the OKF Markdown as body. When the
work file has `thread:`, add `&thread=<threadId>`, so the note shows on that thread; the
result's `thread` says it is there. Read `ontology/knowledge` once before the first write
in a conversation. Use a stable key built from the path, so a retry applies once. Read
the result back and give the developer its link. Use the team's preferred terms
throughout.

Ask before the first write of each kind in a session; one yes covers later ones of
the same kind.

## No plans

Sessions do not write or publish a plan: no Plan notes, no plan documents, and no
planning stage before coding. Every published note becomes a permanent knowledge
document on the thread. Start building after reading the thread's guidance, share
progress in short thread comments as you go, and publish only genuinely reusable
lessons (plus an optional **Result** note at close-out).

## Lesson

One lesson per document. A lesson applies as soon as it is published, with no accept:
every later thread it matches — and every local or delivery session whose runtime signals
match its `triggers` — gets it with its text. It never binds like a decision.

Before publishing, check the **4-part publishing bar**:
1. **Team-wide and reproducible** on a clean checkout or sandbox (never laptop-specific home
   paths, Homebrew paths, local slot state, or personal machine quirks — put those in private
   memory with `create memory` or drop them).
2. **Still true after this change merges** (never a bug your own branch just fixed or a
   one-off verification recipe — keep those on the change description or Result note).
3. **Concrete trigger** (`triggers` with `paths`, `errors`, or `commands`, plus Symptom and Fix).
4. **Revise before creating:** search first (`search knowledge?q=<symptom words>&type=lesson`)
   across all topics. When an existing lesson covers it, revise that one instead of adding
   another; publishing a near-duplicate or a lesson with personal machine paths is refused.

- **Path:** `lessons/<short-slug>.md`; key `lesson-<short-slug>`.

```markdown
---
type: lesson
title: '<Symptom in a few words> — <fix in a few words>'
triggers:
  paths: ['<repo directory prefix, e.g. apps/studio/server/src/knowledge_files>']
  errors: ['<exact error substring or exit symptom>']
  commands: ['<command token, e.g. cargo test>']
supabuild:
  applies_to: [<its topic: the scope or component keys it is about, from the context search>]
  recorded: <YYYY-MM-DD>
  rationale: 'Lesson from local work on <repo> branch <branch> by <name>.'
  supersedes: <documentId of the older lesson it replaces, or omit>
  links:
  - rel: references
    target: <documentId or path of a related decision or note>
---

# <Symptom> — <fix>

## Symptom
What you saw: the exact error or behavior, and where.

## Fix
What made it work, with the command or code location (`path/to/file.rs:123`).

## Verified
What was checked, and how.

## Suspected
What is believed but not checked. Write "none" when everything above was verified.
```

Every lesson carries its topic in `applies_to`, so later work on that topic finds it, not
only work that happens to use its words. Name the keys yourself when you know them. On a
thread you may leave `applies_to` out: the thread gives its own topic (the keys of its scope
and decisions, else the team's terms both the thread and the lesson name), and the result's
`topic` says which keys were added and from where. Check them; when they are wrong, revise
the lesson with the right keys. A lesson with no `applies_to` and no thread topic to take is
refused, and nothing is published: add `applies_to` and publish again with the same key.

Leave out `status`: a lesson needs no decision. Lessons published earlier as `type: note`
under `notes/lessons/` still count as lessons.

## Decision

Propose only a choice teammates need to make between reasonable options that affect
how people use or build the product. Check `search knowledge/context` first. If the
choice is settled or only concerns this implementation, use the change description
or a code comment. If neither is available, give the wording in your reply.

Write standalone Markdown for someone who missed the thread, even on revisions.
Aim for about 100 words in a few short paragraphs. Link to a page for detail.
For architecture decisions, keep the affected contracts, owner and evidence in
the decision itself. Explain unfamiliar terms.
Keep risks distinct from observed facts in both body and rationale. Preserve “may”
when the source gives no frequency. Ask about gaps that affect the choice. Keep
the reasoning in the body. Keep to one choice. If a source also mentions a test
fix or a rule that applies whichever option wins, omit it from the proposal.
Never ask for approval of a fix alongside the product choice.

- **Path:** `decisions/<short-slug>.md`; key `decision-<short-slug>`.

```markdown
---
type: decision
title: '<The choice, stated as the rule it would set>'
supabuild:
  status: proposed
  applies_to: [<scope or component keys>]
  rationale: '<Why the recommended option matters to the people affected.>'
  supersedes: <ID or path of the accepted decision this replaces, or omit>
  links:
  - rel: references
    target: <documentId or path of related guidance>
---

<In one or two plain sentences, name the feature or migration, explain what it
does and describe the problem people face.>

<What should we do? Why prefer it to the other realistic options? Explain what
happens if we leave things as they are.>

<Who will notice a difference if the team accepts this, and what changes for them?>
```

Example body for a proposal to delay notifications during quiet hours

> Project alerts reach everyone as soon as a task changes. A teammate working
> late can wake people in another time zone.
>
> Hold routine alerts during each recipient’s quiet hours. Sending everything
> immediately risks waking people. Muting everything could hide an urgent page.
>
> If accepted, teammates get routine updates in the morning. Urgent pages
> still reach them right away.

For team-wide decisions, omit `deciders` (leaving the proposal open to all approvers) and
do not loop `shares` over the whole team — it routes automatically to the organization or
project Slack Alignment channel when configured. Only name specific `deciders` or call
`shares` when targeting specific people.

Tell the developer it waits for a person's decision. When the result shows
`ownProposal`, say nobody else has reviewed it and offer to ask a teammate who can
approve (`teammates?grantors=approve`). Do not accept it for them unless they say so.

## Revising a document

A document keeps one id and gains versions; never publish a copy at a new path (no
`-v2`, `-v3`). When feedback changes a proposal, or a decision needs a change:

1. `read knowledge/<documentId>` and keep its `revision`.
2. **A title or wording fix that does not change the meaning** (a typo, a number the body
   already says, a clearer sentence):
   `create knowledge/<documentId>/amendments?key=<key>&revision=<revision>` with JSON
   `{"rationale":"why","title":"new title","edits":[{"old":"exact text","new":"new text"}]}`
   (`title`, `edits` or both). On accepted guidance it applies at once when the person may
   approve, and the thread shows it with its reason and changes to every follower; otherwise
   it waits for a person as a pending version.
3. **Anything that changes the meaning** waits for a decision:
   `create knowledge/<documentId>/revisions?key=<key>&revision=<revision>&reason=<why>` with the
   full new OKF Markdown as body (add `&respondsTo=<messageId>` when it answers a message).
   - For a decision, keep the [full proposal](#decision) readable on its own. Explain
     the current situation and the proposed change in the body, even on a revision.
   - A proposal gets the new text and stays proposed; anyone who may edit it can revise it.
   - A rejected proposal reopens as a proposal; its rejection stays in its history.
   - An accepted document keeps its text: the new text becomes its pending version, which
     a person accepts or rejects. Do not revise accepted guidance for a title or wording fix.
4. Give each change its own short reason (the amendment's `rationale`, or `reason`). Leave the
   document's `rationale` as it is: never append "Amended: …" to it.
5. Publish a new document with `supersedes` only for a genuinely different decision.

A `create knowledge/<path>` refused because the path exists names the document id: revise
that document. A revision is the session's proposal for the work, as a new proposal is.

## Result

Optional, at close-out, after the change is raised on the thread: the change on the
thread already shows what came of the work.

For a heavy run (a migration over real data, a load or metering run, a multi-agent
behavioral eval transcript, or a long multi-step live check), publish a Result note on the
thread with a short summary on top and the scrubbed output in a fenced block (no tokens,
keys or customer data). Shorter checks — unit/integration commands and pass summaries, or a
compact before→after response, DB state/query plan, or event payload — stay in the change
description or a change comment (`changes/<changeId>/comments`). Never screenshot test
runner output, never upload a `.txt` file as media, and never commit logs to the branch.

- **Path:** `notes/results/<repo>--<branch>.md`; key `result-<repo>-<branch>`. If a
  result for that branch exists already (a second close-out), add `--<YYYYMMDD>`.

```markdown
---
type: note
title: 'Result: <one-line idea>'
supabuild:
  applies_to: [<scope or component keys>]
  rationale: 'Result of local work on <repo> branch <branch> by <name>. Reference only; publication does not accept or approve the work.'
  links:
  - rel: references
    target: <related decision or note, by documentId or path; or omit links>
---

# Result: <one-line idea>

- **Change:** <the change's link on the thread>
- **What changed:** <two or three sentences>
- **What was checked:** <commands, live checks, evals>
- **Heavy check:** <omit unless it was a migration over real data, a load or metering run, or a long multi-step flow: a short summary, then the full scrubbed output in a fenced block>
- **Left out:** <what was not done or could not be live-checked, and why>
- **Lessons:** <links, or none>
- **Decisions proposed:** <links, or none>
```

## Concern

When a term or an accepted decision no longer matches the code. It records the
concern; it does not reopen the decision.

- **Path:** `notes/concerns/<short-slug>.md`; key `concern-<short-slug>`.

```markdown
---
type: note
title: 'Concern: <record> looks stale'
supabuild:
  rationale: 'Reported by <name> from local work on <repo> branch <branch>. Reference only.'
  links:
  - rel: references
    target: <documentId or path of the decision>
---

# Concern: <record> looks stale

What the record says, what the code does now (`path/to/file.rs:123`), what was
verified and what is only suspected.
```

A term cannot be changed from here; the instance learns terms from conversations and
code, and people correct them in their Hamster instance. Tell the developer which term looks
wrong so they can correct it there.
