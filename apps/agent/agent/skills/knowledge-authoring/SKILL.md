---
name: knowledge-authoring
description: Author team knowledge as OKF Markdown files through draft operations, preserving stable IDs, typed links, decision lifecycle and concurrent work.
---

# Knowledge Authoring

Team knowledge is OKF Markdown in one filesystem store (ADR 0007); there is no document editor. Resolve the intended document by stable ID or path from search or lookup before changing it. A title alone is insufficient when targets are ambiguous.

Knowledge lives on disk: `/workspace/knowledge/published/` is the exact published revision (read-only, indexed by `/workspace/knowledge/MAP.md`) and `/workspace/knowledge/drafts/` is your working tree. Read and search with read_file, grep and glob; write drafts with write_file, then save (durable draft) or checkpoint (publish) with system_knowledge_files. File by kind: `decisions/`, `scopes/`, `methods/`, `goals/`, `features/`, `notes/`, `briefs/`. Every file needs YAML frontmatter with a nonempty `type`. Keep the stable `id` when renaming. Express relationships as typed `supabuild.links` entries (`rel`, `target` by ID or relative path) or relative Markdown links, so backlinks and traversal stay derivable from the files.

Decisions carry `supabuild.status: proposed`, `rationale`, `applies_to` and provenance. Only a human acceptance in Studio makes a decision accepted, rejected or superseded; never write those states yourself and never edit an accepted decision in place. To change accepted guidance, author a replacement proposal with `supabuild.supersedes` naming the accepted decision; the accepted one stays effective until the replacement is accepted.

Publication is a System command against your base revision. On overlap, reread the current revision and reconcile rather than overwriting. On uncertain completion, inspect the original operation before retrying. Report exact revisions and whether work is a local draft, a saved checkpoint, published or accepted; conversation prose alone is not a saved document.
