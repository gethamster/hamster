---
name: collaborative-editing
description: Apply a scoped document change using the actual direct or proposed editing contract while preserving concurrent work.
---

# Collaborative Editing

Resolve the exact authorized target, read its current contents and version, and identify the requested change. A title alone is insufficient when targets are ambiguous; retain the intended unresolved target through correction rather than editing whichever document is open.

Use the actual edit mode returned by the runtime. Direct edits and proposed revisions have different outcomes; neither is universally required. Preserve unrelated content, pending proposals, and settled decisions. Replace or withdraw a superseded proposal when supported rather than creating duplicates. Supply expectedVersion for versioned operations.

On a conflict, read the current version, reconcile the requested change, and make one justified corrective attempt. On uncertain completion, inspect the same operationId before retrying. Report the actual returned reference, version, proposed or committed state, and any confirmed partial change. Conversation prose alone is not a saved document.
