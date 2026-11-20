# Claim notes

A claim note says, in the team's published knowledge, that a person is working on one
idea from a local session. It is a stop-gap until local sessions can join the idea's
thread. It decides nothing, needs no approval and goes stale on its own.

Publish, refresh or release a claim only after the developer agrees. Tell them in
plain words ("I'll note in Supabuild that you're on this, so nobody starts the same
thing"), never the paths or keys below.

## Shape

A link target is a document id or a document path from the knowledge root (for
example `decisions/<name>.md`).

- **Type:** `note`, with no `supabuild.status` (reference standing).
- **Path:** `notes/claims/<repo>--<branch>--<YYYYMMDD>.md`, where `<repo>` is the
  repository name (`oss-system`), `<branch>` is the branch with `/` replaced by `-`,
  and the date is the day this note was published.
- **Create key:** `claim-<repo>-<branch>-<YYYYMMDD>`, so a retry, or a second refresh
  on the same day, returns the same note.
- **Stale after:** 7 days without a touch. "Last touched" is the publish date of the
  newest live claim for that repository and branch.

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
- **Started:** <YYYY-MM-DD of the first claim for this branch>
- **Last touched:** <YYYY-MM-DD, today>
- **Replaces:** <path of the previous claim for this branch, or none>
- **Related work:** <thread, change or pull request links, or none>

Stale after 7 days without a touch. If you want to work on this idea, ask <name>
first; if the claim is stale, it no longer holds.
```

Publish with `create knowledge/<path>?key=<key>` and the note as body. Read it back,
then record its link and path in the work file's `claim:` and `claim-path:` lines.

## Find

List live notes with `read knowledge?type=note&standing=reference&limit=500` and keep
those whose `path` starts with `notes/claims/`. A released claim is `historical` and
drops out of that listing; also drop any claim with a matching `--released` note.
For each live claim, read the newest one per repository and branch: its
**Last touched** date says whether it is active (within 7 days) or stale.

## Refresh

When work continues on a later day (at session start, or at close-out when the
change is not yet merged):

1. Publish a new claim for the same branch with today's date in the path and key,
   the same **Started** date, today's **Last touched** and **Replaces** set to the
   old path (also as a `references` link to the old claim's document id).
2. Release the old claim (below).
3. Update the work file's `claim:` and `claim-path:` lines.

Skip it when the live claim was already published today.

## Release

When the change is merged, the idea is dropped, or someone else takes it over:

1. Read the claim to get its `revision`.
2. Record a retire decision on it:
   `update knowledge/<documentId>/decision?key=release-<claim key>&revision=<revision>`
   with the body `retire`, a blank line and one sentence saying why (merged, dropped,
   handed over). On a reference note the receipt reads `reject` with
   `rejected reference text`, and the note moves to historical standing, where the
   overlap check no longer counts it (verified on Foundry, 20 November 2026).
3. If that is refused (the developer may not have the approve permission in this
   project), publish a release note instead at
   `notes/claims/<repo>--<branch>--<YYYYMMDD>--released.md`, key
   `release-<claim key>`, `type: note`, linking the claim's document id with `rel: references`,
   with one line saying who released it and why. The overlap check treats a claim with
   a matching release note as released.

Knowledge has no delete, and changing an existing document otherwise goes through
Chief, which is a full agent turn. A retire decision is the cheapest supported way to
end a note, and a new dated note is the cheapest way to touch one.

## Replacing claims with threads

When local sessions can join an idea's thread, the overlap check reads threads only,
"claim" becomes "join or start the idea's thread", and release becomes linking the
merged change to it. Live claim notes then go stale on their own.
