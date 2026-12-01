# Learning evaluation contracts

This backfill follows the private memory, project vocabulary, and Knowledge
implementation. The nine artboards use authored Grok Bot, Claude and ChatGPT
conversations with example System MCP calls. Secondary Studio Knowledge views
use fixtures.
Live results belong in the [learning ledger](../evals/learning/results.md).

| Workflow | Contracts | Implementation history |
| --- | --- | --- |
| Remember, recall, correct and forget | LEARN-01, LEARN-03 | `41a6fdb0` |
| Private dreaming and private lesson offers | LEARN-04–05 | `41a6fdb0` |
| Learn and correct project vocabulary | LEARN-06–07 | `c2d2c0e7`, `97b2b7d2` |
| Manage Knowledge documents | LEARN-08 | `a3d41ae7` |
| Capture and apply lessons | LEARN-02, LEARN-09 | Existing LEARN-02 lifecycle check |
| Measure how each lesson is used | LEARN-10 | `lesson_uses_smoke` |

Connected clients can read and change their member’s private memory using the
memory paths. Private memory follows that person within an organization, and
shared Delivery has a separate audience. For dreaming, eligible human messages
from private Studio Chief are part of the setup. The client checks the resulting
memory via MCP.

Private dreaming is scheduled. This build exposes owner-authenticated browser API
operations for status and lesson offers, but has no Studio screen for those
controls. The artboards use observable recall and shared Knowledge to show the
boundary. Clients use Discovery for lesson authoring and the Knowledge decision path to
record a person’s explicit acceptance or retirement at a reviewed revision.
Vocabulary correction and undo use Studio’s Vocabulary changed feed. The code references below describe
implementation and existing check definitions. The illustrated journeys do not
record a run.

## Scenarios

### LEARN-01 — Remember a preference and use it in a fresh conversation

**Given** Ana has connected clients with access to two projects in the same organization.

**When** Ana asks one connected client to remember her preferred decision summary format, then requests a summary in a fresh chat in another client.

**Then** The preference is stored once with delegated client provenance. The fresh client reads it and uses it for the summary. Ben and shared Delivery receive no private fact.

**Evidence:** Retain the delegated client attestation, fact ID and version, exact replay and repeated-wording result, fresh client search and actual answer, and a second member and shared Delivery control.

Implementation and checks: [Private memory runbook](https://github.com/gethamster/oss-system/blob/ad14cd2d/docs/private-memory.md), [Recall at turn start and after compaction](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/agent/src/memory.rs), [Durable private memory regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/tests.rs).

### LEARN-02 — Turn a delivery correction into an accepted lesson

**Given** A finance export was delivered and Ana can share her correction with the project. Ben can accept project guidance.

**When** Ana asks her client to capture the correction via Discovery, and Ben reads and explicitly accepts the reviewed revision from his client.

**Then** One sourced and scoped proposal is created per correction. The proposal changes no delivery guidance. After acceptance, a new matching delivery binds that revision and an unrelated delivery keeps its previous guidance.

**Evidence:** Retain the shared correction reference, capture ID, publication and duplicate refusal, Ben’s decision request and proposal read, proposed and accepted revisions, Ben’s receipt, and bindings before and after acceptance for a matching and unrelated scope.

Implementation and checks: [Chief lesson authoring instructions](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/agent/agent/skills/knowledge-authoring/SKILL.md), [Existing LEARN-02 regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/knowledge_files/lifecycle_smoke.rs#L1467), [Scoped guidance selection](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/knowledge_files/selection.rs).

### LEARN-03 — Correct a private fact and stop it being learned again

**Given** Ana has an explicit remembered preference and its current revision is available.

**When** Ana corrects the preference and later forgets it.

**Then** The correction updates the same fact at its current version. Forgetting removes it from future recall and search, and prevents automatic restoration from suppressed wording or the original evidence. An explicit remember can restore it as a new fact.

**Evidence:** Keep the original and corrected versions, stale-version refusal, forget receipt, new-turn recall/search, suppression and reindex result, and explicit remember-again receipt. Keep prior chat history separate from current memory.

Implementation and checks: [Forgetting guarantees and limits](https://github.com/gethamster/oss-system/blob/ad14cd2d/docs/adr/0011-private-memory-and-dreaming.md), [Forget and relearn regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/tests.rs).

### LEARN-04 — Learn a durable personal fact from private conversation

**Given** Ana has private dreaming enabled and makes a durable statement about herself in her own Chief conversation in Studio.

**When** The scheduled private dreaming run settles supported evidence and Ana later asks her fresh connected client for the current fact.

**Then** The fact is available as inferred private memory with dreaming provenance. Forwarded text and shared Delivery messages do not supply private dreaming evidence.

**Evidence:** Retain the human-source capture, verified run identity and outcome, fact origin and citation, and a fresh read and answer after settlement. Include forwarded and shared-message controls and prove no project publication.

Implementation and checks: [Private dreaming cadence and evidence](https://github.com/gethamster/oss-system/blob/ad14cd2d/docs/private-memory.md), [Evidence capture](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/evidence.rs), [Dreaming batch regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/tests.rs).

### LEARN-05 — Keep private dreaming from changing protected or shared knowledge

**Given** Ana has a protected explicit fact. New private evidence contains conflicting or quoted text and may support a reusable lesson.

**When** A scheduled run evaluates that evidence.

**Then** Unsupported changes and changes to protected facts are refused. A supported private lesson offer stays with its owner. Private evidence and offers never become project knowledge on their own.

**Evidence:** Retain the isolated snapshot and verifier result for a protected edit and quoted instruction, unchanged memory head on rejection, and the owner-only offer from a separate supported run. Confirm project knowledge is unchanged. Use the owner-authenticated browser API for status evidence because this build has no lesson-offer screen.

Implementation and checks: [Dreaming verification and private offers](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/dreaming.rs), [Owner-only lesson publication implementation](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/lessons.rs), [Scripted proposal and lesson tests](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/intelligence/memory/tests.rs).

### LEARN-06 — Learn project vocabulary from shared evidence

**Given** Project members use a supported name in shared work. A different name appears only in private evidence.

**When** Project vocabulary learning settles a verified batch and a member looks up the resulting term from a connected client.

**Then** The supported shared term is accepted with System vocabulary attribution. The private-only name stays out of published terms. Chief uses the learned meaning on a subsequent relevant request.

**Evidence:** Retain shared and private evidence IDs, the applied batch and System vocabulary receipt, the learned term revision, the private-only hold, and the next Chief context read and scoped output.

Implementation and checks: [Product vocabulary runbook](https://github.com/gethamster/oss-system/blob/ad14cd2d/docs/product-vocabulary.md), [Learning, private evidence and apply regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/vocabulary/tests.rs).

### LEARN-07 — Correct learned terminology and prevent an undone term from returning

**Given** An editor can see a learned change in Knowledge’s Vocabulary changed feed.

**When** The editor corrects a term or undoes an unwanted learned change.

**Then** The correction is attributed to the editor and protected from automatic rewriting. Undo removes the learned term from current use and suppresses the same unwanted wording. Connected-client lookups reflect both changes.

**Evidence:** Keep the prior and corrected or undone feed entries, term revisions and attribution. Run learning again with conflicting evidence and prove it cannot rewrite the human correction or reintroduce the suppressed term.

Implementation and checks: [Vocabulary changed actions](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/web/src/VocabularyChanges.tsx), [Correction and suppression regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/vocabulary/tests.rs), [Chief vocabulary use](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/agent/agent/instructions.md).

### LEARN-08 — Manage Knowledge with current revisions and readable history

**Given** Ana can edit project Knowledge and has a Markdown reference document to import.

**When** Ana imports and updates the document in Studio Knowledge, then uses MCP to search and read the current and prior revisions.

**Then** The document is saved as reference knowledge with custom metadata preserved and imported approval claims removed. Current and historical revisions remain distinguishable. Search filters the readable collection before paging.

**Evidence:** Retain imported and stored bytes, document ID and before/after revisions, the stale-save refusal, historical read, and a search hit beyond the first unfiltered page. Include an unreadable-record control.

Implementation and checks: [Knowledge authoring and browsing contract](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/docs/implementation.md), [Import and revision handling](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/knowledge_files/studio.rs), [Knowledge browser check](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/web/tests/knowledge.browser.mjs).

### LEARN-09 — Replace or retire a lesson without rewriting its history

**Given** A scoped lesson has been accepted and later evidence calls for a change.

**When** The team reviews and accepts a replacement through a connected client, or explicitly retires the reviewed lesson through a client in a separate case.

**Then** The existing accepted revision continues to bind until a replacement is accepted. A new matching delivery uses only the effective revision. Rejected or retired guidance stops binding while history and receipts remain readable.

**Evidence:** Keep the old accepted, proposed replacement, accepted replacement and historical revisions, reviewed acceptance or retirement receipts, and matching bindings at each transition. Include a rejected replacement and unrelated scope control.

Implementation and checks: [Lesson corrections and retirement](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/agent/agent/skills/knowledge-authoring/SKILL.md), [Lesson replacement and retirement regression](https://github.com/gethamster/oss-system/blob/ad14cd2d/apps/studio/server/src/knowledge_files/lifecycle_smoke.rs#L1547).

### LEARN-10 — See how a lesson is used and which ones are worth a look

**Given** Lessons were served to several threads, by delivery bindings and by local sessions reading a thread's guidance, and those threads ended in merged, rejected, reworked or failed work.

**When** A member reads a lesson from a connected client or opens its page in Studio.

**Then** It shows how many threads were served the lesson, opened it and cited it, and how that work ended. A lesson served often and never used, or one whose threads mostly failed, is marked worth a look with the reason. Nothing retires or reorders the lesson on its own.

**Evidence:** Keep the guidance reads and lesson reads that recorded the uses, the comment that cited a lesson, the measure from the client read and the Studio page in light, dark and phone width, and a lesson with no uses as a control.

Implementation and checks: [Lesson measurement](https://github.com/gethamster/oss-system/blob/main/apps/studio/server/src/knowledge_files/lesson_uses.rs), [Lesson measurement regression](https://github.com/gethamster/oss-system/blob/main/apps/studio/server/src/knowledge_files/lesson_uses_smoke.rs).
