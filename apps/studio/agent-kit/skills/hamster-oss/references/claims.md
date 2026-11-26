# Claim notes (fallback)

A claim note says, in the team's published knowledge, that a person is working on one
idea from a local session. Use it only on an instance that cannot list threads by
words or let a local session join one (`read threads?q=` or
`create threads/<threadId>/participants` answers `not_found` or `method_not_allowed`);
elsewhere the session joins the idea's thread ([skill step 1](../SKILL.md)). A claim
decides nothing, needs no approval and goes stale on its own.

Publish, refresh or release a claim only after the developer agrees. Tell them in
plain words ("I'll note in your Hamster instance that you're on this, so nobody starts the same
thing"), never the paths or keys below.

## Shape

A link target is a document id or a document path from the knowledge root (for
example `decisions/<name>.md`).

- **Type:** `note`, with no `supabuild.status` (reference standing).
- **Path:** `notes/claims/<repo>--<branch>--<YYYYMMDD>.md`, where `<repo>` is the
  repository name (for example `web` for `acme/web`), `<branch>` is the branch with `/` replaced by `-`,
  and the date is the day the claim was first published.
- **Create key:** `claim-<repo>-<branch>-<YYYYMMDD>`, so a retry returns the same note.
- **Stale after:** 7 days without a touch. "Last touched" is the claim's
  **Last touched** line, which each refresh updates in place.

```markdown
---
type: note
title: 'Claim: <one-line idea>'
supabuild:
  rationale: 'Short-lived claim from a local session: <name> is working on this idea on <repo> branch <branch>. Reference only; it decides nothing and is stale after 7 days without a touch.'
  links:
  - rel: references
    target: <documentId or path of a related decision, scope or feature; one entry each, or omit links>
---

# Claim: <one-line idea>

- **Who:** <name from the instance root>
- **Repository:** <owner/repo>
- **Branch:** <branch>
- **Idea:** <one line, in the team's terms>
- **Started:** <YYYY-MM-DD, the day the claim was first published>
- **Last touched:** <YYYY-MM-DD, today>
- **Related work:** <thread, change or pull request links, or none>

Stale after 7 days without a touch. If you want to work on this idea, ask <name>
first; if the claim is stale, it no longer holds.
```

Publish with `create knowledge/<path>?key=<key>` and the note as body. Read it back,
then record its link and path in the work file's `claim:` and `claim-path:` lines.

## Find

List live claims with
`read knowledge?path=notes/claims/&type=note&standing=reference&limit=500`. A released
claim is `historical` and drops out of that listing. For each live claim, its
**Last touched** date says whether it is active (within 7 days) or stale. Older claims
may have a newer dated claim, or a `--released` note, for the same branch: the newest
dated claim counts, and one with a matching `--released` note is released.

## Refresh

When work continues on a later day (at session start, or at close-out when the
change is not yet merged), change the claim in place:

1. Read the claim to get its `content` and `revision`.
2. `update knowledge/<documentId>?key=touch-<claim key>-<YYYYMMDD>&revision=<revision>`
   with the whole note as body, **Last touched** set to today and anything else that
   changed (related work, idea). Keep the frontmatter, and leave out `status`.

Skip it when **Last touched** is already today. Only the person who wrote the claim's
current text can change it this way; for anyone else's claim, see the overlap check.

## Release

When the change is merged, the idea is dropped, or someone else takes it over:

1. Read the claim to get its `revision`.
2. Retire it:
   `update knowledge/<documentId>/decision?key=release-<claim key>&revision=<revision>`
   with the body `retire`, a blank line and one sentence saying why (merged, dropped,
   handed over). The receipt reads `retire`, and the note moves to historical
   standing, where the overlap check no longer counts it.

The person who wrote the claim's current text retires it with their edit permission;
approve permission is not needed. Someone else's claim needs a person with approve, or
it goes stale on its own. Knowledge has no delete: a retire is how a note ends.

## When the instance supports joining

Once the instance answers `read threads?q=`, find or ask Chief for the idea's thread,
join it and record `thread:` in the work file. Release any live claim for the same
branch with a retire saying the work moved to the thread.
