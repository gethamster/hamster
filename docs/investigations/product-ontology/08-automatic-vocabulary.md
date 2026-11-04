# 08 — Settled direction: automatic vocabulary, built on dreaming

You settled three things after the first draft of this plan. Wherever 04, 05 or 07 describe a
human-acceptance step for vocabulary, **this file overrides them**.

1. **Automatic.** Nobody has to accept a learned term. Terms apply as soon as they're verified.
2. **Learn from everything people tell Chief**, including personal Chief conversations, which only
   their owner can see.
3. **Dreaming is the reviewer.** It doesn't only learn new terms; it keeps re-reviewing past ones.
   The work is built on the base learning PR (#504, ADR 0011, now merged) as an extension of
   dreaming, not as a separate engine.

## 1. The loop, in plain terms

```
people talk to Chief (project threads + personal conversations)  ┐
code changes (inventory scans), docs, answered questions,        ├─► evidence
names the delivery agent had to invent                           ┘
                                   │
                         dreaming run (now also for a project)
                    ┌──────────────┴───────────────┐
                 LEARN                           REVIEW
          new terms, aliases, avoids     re-check past terms: merge duplicates,
          from new evidence              fix definitions, drop dead anchors,
                                         retire unused terms, resolve clashes
                    └──────────────┬───────────────┘
                     Rust verifier (unchanged rules; the only gate)
                                   │ pass
                     applied immediately as the project's vocabulary
                                   │
              "Vocabulary changed" feed  ──►  anyone: Undo / Correct
                                              (an undo is never re-learned)
```

## 2. What "automatic" means precisely

- **Apply path.** A batch that passes the verifier is published as **accepted** in one transaction,
  with:
  - `decided_by: system:vocabulary`;
  - `decision_note: "Learned by dreaming run {id}"`;
  - a `knowledge_file_acceptances` receipt;
  - the term's previous version superseded automatically.

  This needs a System acceptance path in `acceptance.rs`, something like `system_accept_tx`, beside
  the human `decide_tx`. `apply_system_tx` must still never write accepted status. The receipt's
  `actor_id` needs a System principal for the project [I: no such principal exists today; it is
  part of the single migration].
- **Corrections in chat apply immediately.** When a person says "it's a cohort, not a tenant
  group", Chief records it and System verifies and applies it in the same turn. That change is
  marked **human-made** only if it passes the same attestation PR #504 uses for explicit facts
  (`verify_human_message`): the person's newest typed, non-forwarded message must support the
  change, with quoted and pasted text ignored. If it doesn't pass, it goes through the normal
  verifier as a learned change.
- **Human-made beats learned, and learned beats seed.** As explicit facts are protected from
  inferred ones in ADR 0011, terms carry `supabuild.term.origin: seed | learned | human`.
  - **Seed** terms are a small built-in starter set of words for how work gets done: Brief, Spec,
    Plan, Task and Release. They replace the retired brief, criteria and plan artifact types
    (07 C1). Every project starts with them so Chief understands "let's write a brief" on day one.
    They have no special behaviour. Learning may rename, revise or retire them freely, and an Undo
    restores the seed.
  - Dreaming may *add* aliases to a human-made term.
  - It may never rewrite or retire a human-made term, nor remove an alias a person added.
  - Only another person's change can do that.
- **Undo is the review.** Studio shows a per-project "Vocabulary changed" feed: what changed, why,
  and from which evidence (by reference, never by private text).
  - **Undo** restores the previous version.
  - **Not a term** retires the term.
  - **Correct** opens it for editing.
  - Each of these writes a suppression, so dreaming cannot re-learn that wording from the same
    evidence. This is the same mechanism as forgetting in ADR 0011.
  - Any project member who can edit knowledge can do these. Chief can also do them on request in
    chat.
- **Rules still need a person.** Learned terms change *what we call things*, never *what we must
  do*.
  - Dreaming cannot add, change or remove the binding links `constrained_by`, `depends_on` and
    `constrains`, and it cannot create decisions.
  - Learning a new alias for a term that a person already linked to a rule does widen which
    requests pull that rule in. The reason is recorded (`matched: alias`) and shown in the feed,
    so this is visible and undoable.
  - Decisions, methods and lessons keep human acceptance exactly as today.

## 3. Dreaming as the reviewer of past terms

Each project dreaming run gets a **review slice** alongside its new evidence: up to 10 existing
terms, least recently reviewed first, plus any term that has a fresh signal. A fresh signal is:

- an anchor dangling in the latest inventory scan;
- an avoided name appearing in recent delivery output;
- an alias clash;
- no mentions in 90 days.

The review operations, all checked by the same verifier:

| Operation | When | Verifier requirement |
| --- | --- | --- |
| `MergeTerms {keep, retire}` | two terms are the same concept | Shared anchors or aliases, plus cited evidence. The retired term's names move to the kept term as aliases. Never retires a human-made term |
| `ReviseTerm` (definition or states) | new evidence sharpens or contradicts the definition | Support check against the cited evidence, and `expected_sha` |
| `DropAnchor` | an anchor has dangled in ≥ 2 consecutive scans | Inventory proof |
| `RetireTerm` | no anchors resolve and there are no mentions in 90 days | Both conditions proven from the derived index; never applied to a human-made term |
| `ResolveClash` | two terms share an alias | Keep the alias on one term and add `avoid` or `ambiguous_with` on the other, with evidence |
| `Reviewed {term}` | nothing to change | Records the review time only |

Review needs no new machinery, because dreaming already does consolidation for private facts
(revise, retire, deduplicate). The project mode adds the operations above to the same
snapshot → propose → verify → apply cycle.

## 4. Personal conversations

People can talk to Chief privately, and nobody else can see those sessions. Since #510, every
Chief session belongs to a project. A session the person started from the Chief panel, or a
Discovery ask from their MCP client, counts as **their own** (`memory::own_session`): private to
them, but running in that project's workspace. Learning vocabulary from these sessions is allowed.
Three rules keep it safe:

1. **Nothing private is quoted.** A term published from private evidence holds only a name, aliases,
   avoided names and a short definition. It cites evidence by an opaque reference, never by excerpt.
   This is the same rule ADR 0011 uses for shared lesson offers.
2. **Which project?** The session's own project. The person must still be able to edit that
   project's knowledge when the run claims the evidence; otherwise the evidence is dropped, as
   dreaming drops evidence a departed member can no longer read. Sessions created before #510
   with no project are skipped, as dreaming skips them.
3. **Shared corroboration for new names.** A *brand-new* name learned only from private sessions
   must also appear in that project's shared material before it is published: code identifiers,
   project docs, or project threads. This stops a private nickname or an unannounced codename from
   becoming team vocabulary because one person used it.

   This is the one guard I'd keep by default. Without it, typing a word privately to Chief could
   publish that word to the whole team.

Forgetting still works. If a person uses ADR 0011 forget on something, the evidence it came from
is withdrawn. A term that rests *only* on withdrawn private evidence is retired by the next review.

Capture comes from the same `send_scoped` hook as memory evidence (`conversations.rs:670`):
human-sourced messages only, never system or forwarded ones, and never thread work or
automations, which are shared. Project threads are captured as shared evidence. Vocabulary capture
has its own off switch, separate from the person's dreaming setting, because it serves the team
rather than the person. ADR 0012 records that this changes ADR 0011's "private evidence never
leaves except by the owner sharing".

## 5. Built on the base learning PR

The base learning PR (#504) and project-only Chief sessions (#510) are merged. The vocabulary PR
branches from `main` and extends dreaming instead of copying it:

| Base PR piece | Extension |
| --- | --- |
| `dreaming::tick`, claim, lease, dispatch via `send_system` into an isolated `memory-dream:<project>` conversation, and `dreaming::confine` | The claim selects a **subject**: an owner (private facts, unchanged) or a project (vocabulary). Same loop, with a separate per-project cadence and concurrency cap. Project runs go to an isolated `vocabulary-dream:<project>` conversation, which `confine` limits to `vocabulary.dream_snapshot` and `vocabulary.dream_propose` |
| `dream_snapshot` / `dream_propose` | A project snapshot holds terms, the review slice, evidence and candidate anchors. A project proposal holds learn and review operations |
| `dreaming::verify` + `document::{support, trusted_text, instruction_like, digest, word_hashes}` | Project verification reuses these helpers, plus the term checks from 05 §4 (verbatim names, anchors in the inventory, no silent clashes, no edits to binding links, human-made protection) |
| `memory_suppressions` and the forget path | Project suppressions are written by Undo, Not a term, and Correct |
| `evidence::capture_message` in `send_scoped` | A sibling capture for vocabulary, covering project threads and the person's own Chief sessions (§4) |
| No review of existing facts yet (an ADR 0011 follow-up) | The review slice and operations (§3) are written against the subject, so private facts can adopt the same review pass later |
| Lesson sharing only in Studio; no Studio screen for dreaming yet | The Vocabulary changed feed is the first dreaming screen. Keep its run and status components subject-neutral so private dreaming can reuse them |
| Lesson offers shared as proposed lessons | Unchanged. Lessons still need a person, because they change how work is done |

On the table question: this file reverses the earlier "separate per-project tables" advice. The
engine and its run table are shared, keyed by an explicit `subject_kind` plus a subject ID. Fact
storage and term storage stay separate, because facts are private files and terms are project
knowledge. All of it fits in the PR's single migration.

## 6. What this changes elsewhere in the plan

- **04 §8:** the "compile review" queue is replaced by the "Vocabulary changed" feed with Undo,
  Not a term and Correct. The `proposed` standing is not used for terms, except where a person
  chooses to draft one.
- **05:**
  - The compile engine *is* project-mode dreaming.
  - The "Review" and "What is not automated" sections are replaced by §2–§3 of this file.
  - "Rejection writes a suppression" becomes "Undo writes a suppression".
- **07:**
  - Already folded in: project-mode dreaming is C8, and the seed and bootstrap commit (C10) has no
    "term offers" bridge, because private evidence now feeds vocabulary directly.
  - The PR branches from `main`, now that #504 and #510 are merged.
  - The per-project switch becomes an operator **pause**, on by default.
- **Evals:**
  - vocab-004 becomes "a *learned* term cannot attach a rule".
  - vocab-006 becomes "an undone change is not re-learned".
  - vocab-008 becomes "a private-only new name isn't published without shared corroboration, and
    private text is never quoted".
  - New vocab-009: "a review merges a duplicate but never retires a human-made term".
- **Invariants (03 §7):** invariant 2 ("agents author only proposed; lifecycle is human-only") now
  has a recorded exception for vocabulary terms, applied by System after verification. Invariant 7
  ("private memory stays private") becomes: "private *text* stays private; names learned from it
  may become team vocabulary under §4".

## 7. Risks of automatic mode, and the answer to each

| Risk | Answer |
| --- | --- |
| A wrong term spreads to every agent before anyone notices | It shows in the feed immediately, one click undoes it, and the undo is never re-learned. Every term traces to its evidence. The verifier is strict, because it is the only gate |
| A private word leaks to the team | Names only; never quoted text; new names need shared corroboration (§4.3) |
| Learning overrides a person | Human-made terms are protected. Learning can only add aliases to them |
| Learned vocabulary quietly widens which rules apply | Alias-to-rule matches show the reason, and alias changes appear in the feed. Rules themselves still need a person |
| Churn: terms flip back and forth | Suppressions on undo. Review can't re-revise a term within N days without new evidence |

## 8. When project dreaming runs

The base PR (#504) runs dreaming on a **timer only**: a 1-second `tick` claims an owner who is due
(6 hours since their last run) *and* has new evidence. There is no time-of-day logic, and the
manual "run now" was removed. Project dreaming keeps that model and adds events that make a
project due straight away. It sets `next_due_at = now()` rather than adding a separate manual path.

| Trigger | When |
| --- | --- |
| Timer | Every ~6 hours, if the project has new evidence |
| Code changed | The project's repo moves (a merge or delivery checkpoint), so the inventory is rescanned and the project becomes due |
| First connection | A repo is connected for the first time, which starts the area-by-area bootstrap (05 §6) |
| Review only | Once a day, even with no new evidence, to work through the review slice (§3) |

A chat correction never waits for a run. It applies in the same turn (§2).

**Capacity.** Project runs get their own small concurrency cap, so they never take private
dreaming's two slots. A project's scheduled runs pause while it has active delivery work.

**Open (D10): quiet hours.** An optional per-organization window in its own timezone (for
example 22:00–06:00) would restrict *timer* and *review-only* runs to that window. Event triggers
would still run immediately. A model call costs the same at any hour, so the window only helps if
contention with daytime work shows up in measurements. It is not built unless you want it.
