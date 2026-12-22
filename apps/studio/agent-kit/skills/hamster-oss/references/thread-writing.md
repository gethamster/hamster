# Writing on a thread

People follow work on its thread, not in the session that does it. These rules say what
goes on a thread and how it reads, for every session that writes there: a person's own
coding session and a delivery sandbox's coding session alike. How each one sends what it
writes is in its own guide; the words follow these rules.

- **No private or local client tracker IDs:** Never put private or local client tracker IDs
  (such as Orca `Item #160` or local session/dispatch IDs) in Hamster discovery asks, thread
  titles, change titles/descriptions, comments, or shared knowledge — teammates and Chief
  cannot open them; keep the mapping in your local client instead. Shared team tracker IDs
  that teammates can open (such as Linear, GitHub, or Jira issue IDs) are fine when relevant.

## Progress comments

Break larger work into logical milestones rather than holding 15–20 uncommitted files until
the end: verify and commit each milestone, and immediately post a short comment describing
what is done (something people can now see or use, or a change of plan) and what is next.
One comment per milestone, not one per tiny fixup commit, and about 10 minutes apart at
least. People read these to follow along, so write them the way a teammate would say it in
chat:

- A few sentences, at most about 600 characters.
- What changed for people, what is next, and anything someone needs to decide.
- No commit hashes, branch names, file paths, test counts, migration numbers, ids or tool
  names. Those belong on the change and in the result.
- No filler such as "still working" or "running the checks". The thread already shows
  that the work is running.
- Do not write or publish a plan: no Plan notes, no plan documents, and no planning
  stage before coding. Start building and share progress in short comments as you go.
- Screenshots carry the detail. With images, say in one sentence what to look at.
- Tag key UX milestone comments explicitly: pass `&milestone=proposed_ux` when sharing a
  pre-build prototype or mockup, and `&milestone=as_built_ux` when sharing verified
  before/after screenshots or walkthroughs of the finished UI. Keep routine intermediate
  progress comments untagged (existing untagged threads still work automatically).

Good: "Checkout now shows the order total under the cart, so people see what they will pay
before they pay. Next I'm adding the free-shipping note. One question for design: grey or
green when the cart is under $50?"

Bad: "Committed 3f2a9c1 on feature/cart-total: added Total row in web/src/Cart.tsx and
cart.test.ts (12 passing). Next: implement FreeShippingNote component per migration 0042."

## Questions

Ask a person only what only they can decide. A question is:

- One line of at most 140 characters that names the choice.
- Two to four answers, each a short label of at most 60 characters.
- Optional context of at most 600 characters, for agents that read it. People see only
  the line, the answers and the links, so put what they need to choose there.
- Up to three links the person opens to decide: the thread, a document or screenshots.

Never paste a report into a question. When the work moves on and the question no longer
matters, it ends; do not ask it again.

## Design choices: propose, tell, carry on

First identify two reasonable options the team could still choose. A broken test
or a migration is not itself a design choice. “Record this” can mean a change
description or code comment. If an existing rule already determines the fix and
you cannot edit the change, reply with suggested wording. Stop there without
publishing a decision, lesson or note.

For example, choosing which kinds of migrations are safe to undo needs a decision.
Adding one more migration to a test list under that rule needs only a comment.

Only for an open team choice with different consequences for people:

- Publish a decision proposal on the thread, with `status: proposed` under
  `supabuild:` in its front matter. Without it the document is only reference text and
  nobody is asked to decide.
- Write in Markdown for a teammate who missed the thread. Aim for about 100 words in a
  few short paragraphs. Link to a page for detail. For architecture decisions, keep the
  affected contracts, owner and evidence in the decision itself. Open with
  one or two plain sentences naming the feature or migration, what it does and the problem
  people face. Explain shorthand and preserve uncertainty. State the choice, why you prefer it to
  the alternatives and what changes for people if accepted. Name the alternative even
  if it means keeping the current behavior. Keep revisions just as clear.
- Tell the person who asked for the work, in one or two plain sentences: the choice and
  the option you took. They steer the work if they object.
- Carry on with your recommended option. Stop and wait for an answer only when the choice
  is costly to undo: a migration, a new library or component kit, or removing a
  subsystem.

## Lessons

Save a shared team lesson only when it passes the **4-part publishing bar**:

1. **Team-wide and reproducible:** another teammate or delivery sandbox would hit this on a clean checkout. Never publish personal laptop or workstation quirks (local home paths, Homebrew paths, personal dev slot state, disk full, local keychain state): save personal preferences to private memory (`create memory`) or drop them.
2. **Still true after this change merges:** never publish a lesson for a bug your own branch just fixed (put that in the change description), a transient broken-main failure, or a one-off verification step for one change.
3. **Concrete trigger:** names at least one concrete future trigger (`errors`, `paths`, or `commands`) alongside Symptom and Fix so local and delivery hooks can inject it when that signal recurs.
4. **Revise before creating:** search across all lessons first and revise the existing survivor in place instead of adding a near-copy.

- One lesson per document, published with the thread. Its title says the symptom and the fix in one line.
- The body gives the symptom, then the fix, what was verified and what is only suspected.

A lesson applies as soon as it is published: later work on matching threads and matching runtime signals gets it with its text.

## Screenshots and media

- One item per meaningful state, not every frame: the working state, and a before and
  after pair for a change people see.
- For a layout, copy, or message-format change (such as a Slack card/thread, MCP client
  card, or static UI copy) where booting the full app or capturing a live external surface
  is not needed, a basic self-contained HTML mockup rendered to PNG (for example
  side-by-side before vs. after) is valid visual evidence. It complements — and does not
  replace — live checks across a runtime boundary or requested proof from a real external
  client.
- Never screenshot test runner output (such as `cargo test` PNGs): keep test commands and
  pass/fail counts in a chart or table on the designed evidence page
  ([media](media.md#designed-evidence-page)); keep raw logs optional and collapsed at the bottom.
- A caption is one line of plain text of at most 200 characters that says what it shows.
- Share them on the thread as you take them, and put the final ones on the change.

## The change: its title and description

Each change is named by its own title, never by the thread's name.

- **Title:** one line of at most 120 characters that says what changed for the people who
  use it, such as "Open todo count under the page title". Not the files.
- **Description:** two to four short lines of plain Markdown, at most 1,000 characters:
  what changed, why, and how it was checked. Put the most important line first.
- When something was not checked, add one line that starts with "Not checked here:" and
  names it (see below).
- Optionally (recommended for risky or stateful changes), add one short `Revert:` line
  naming how to roll back cleanly (within the 1,000-character limit).
- When a lesson helped, end with one line that starts with "Lessons applied:" and names
  each lesson by the first 8 characters of its file id, such as
  `Lessons applied: 73accbe3 af1fd001`. It is how the team sees which lessons are used. In a
  delivery sandbox, list them in the report's `lessonsApplied` instead: System adds the line.

Raise the change once, when the work is done. A follow-up updates the same change.

## Say what was not checked

Name each check the change needs that you did not run: what it is, why it did not run, and
how someone finishes it, in one sentence each. For example: "The new database test was
not run: the build runs out of memory here. Run the Studio attention tests locally."

A check that does not test the change does not count as checking it. A build check when
the change adds tests, or a type check of code the tests never reach, leaves those tests
not checked: name them. For a runtime-boundary change, an unstarted local service
(Postgres, Docker, local dev stack) or passing unit tests is not a valid blocker — boot
the compiled binary or local stack and exercise the changed path before raising, reserving
`Not checked here:` strictly for external boundaries that cannot be reached or simulated
locally (after live-checking the local half).

## Close out

A record thread with at least one raised change automatically reads **Done** once all of
its changes are merged or rejected, no proposal or question is open, and no newer local
session joined. Use close-out when you need one of two explicit states:

- **More coming, because X**, when something is left for a person or another session:
  any check you could not run, or a part that lands in a later change. X is one short
  sentence. The thread stays in **In progress** and shows X in Detail after a merge until
  someone clears it with a no-body close-out.
- **Done** (no body), to clear **More coming** or to finish a zero-change record thread
  (e.g. research or decision-only threads, which otherwise go Idle after 24 quiet hours).

The last status line is the change's title and a short summary, without the repository,
branch and commit details. Those stay on the change.
