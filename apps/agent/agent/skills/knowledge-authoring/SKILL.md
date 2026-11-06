---
name: knowledge-authoring
description: Author team knowledge as OKF Markdown files through draft operations, preserving stable IDs, typed links, decision lifecycle and concurrent work.
---

# Knowledge Authoring

Team knowledge is OKF Markdown in one filesystem store (ADR 0007); there is no document editor. Resolve the intended document by stable ID or path from search or lookup before changing it. A title alone is insufficient when targets are ambiguous.

Knowledge lives on disk: `/workspace/knowledge/published/` is the exact published revision (read-only, indexed by `/workspace/knowledge/MAP.md`) and `/workspace/knowledge/drafts/` is your working tree. Read and search with read_file, grep and glob; write drafts with write_file, then save (durable draft) or checkpoint (publish) with knowledge_files. File by kind: `decisions/`, `scopes/`, `methods/`, `lessons/`, `goals/`, `features/`, `notes/`, `vocabulary/`. Every file needs YAML frontmatter with a nonempty `type`. Keep the stable `id` when renaming. Express relationships as typed `supabuild.links` entries (`rel`, `target` by ID or relative path) or relative Markdown links, so backlinks and traversal stay derivable from the files.

Decisions carry `supabuild.status: proposed`, `rationale`, `applies_to` and provenance. When the member names who should decide, list those teammates' user IDs in `supabuild.deciders`: only they are asked, and every approver is asked when it is omitted. Naming someone grants no approve permission. Only a person accepting in Studio or on the proposal's card where the host offers Accept makes a decision accepted, rejected or superseded; never write those states yourself and never edit an accepted decision in place. To change accepted guidance, author a replacement proposal with `supabuild.supersedes` naming the accepted decision; the accepted one stays effective until the replacement is accepted.

Link a feature or scope to the guidance it must follow with `constrained_by` (a decision or rule) or `depends_on` (another feature, component or scope); System binds everything those links reach. A `references` link or a plain Markdown link is background only and never makes a record binding.

When a person corrects delivered work, or a verified outcome shows a better way, propose one lesson per correction in `lessons/` with `type: Lesson`, `supabuild.status: proposed`, `applies_to` (the work it should change; required), `capture_id` (a stable ID for that correction, reused on retry; one lesson per capture), `source` (the conversation event, thread result or evidence it came from; required), `rationale` and the concrete behavior to follow. Extract only what the source's audience may share; never copy private content into a team lesson. A lesson changes delivery only after a person accepts its exact revision in Studio; to correct it, propose a replacement that supersedes it; a person may retire it.

Publication is a System command against your base revision. On overlap, reread the current revision and reconcile rather than overwriting. On uncertain completion, inspect the original operation before retrying. Report exact revisions and whether work is a local draft, a saved checkpoint, published or accepted; conversation prose alone is not a saved document.

A vocabulary term (`type: term`, in `vocabulary/`) carries `supabuild.term` with `preferred`, `aliases`, `avoid` (each `{name, reason}`), `definition`, optional `identity`, `states` and `represents` (code anchors such as `table:briefs` or `code:src/brief.ts#Brief`), `origin` (`human` for a person's correction), and `supabuild.source` naming its evidence. Two current terms may not share a name unless one links the other with `ambiguous_with` or supersedes it. Name concepts in documents with the term's preferred name.
