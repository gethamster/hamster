# Adam upstream maintenance

System owns the calendar routine, human-approved grant, child work threads,
continuation, and completion report. Adam owns its implementation and provenance
under `docs/upstream/`; Horde owns coding execution and publication policy.
The daily cadence is **23:00 America/Los_Angeles**. Report when work completes,
fails, or needs human action; remain quiet when nothing changes. Historical
catch-up can span nights. There is no separate morning reporting timer.

## Delivery plan and current position

This is the controlling delivery checklist for the approved catch-up. Update it
when a milestone changes. Adam's `docs/upstream/` ledger owns item-level source
evidence; the owning System work record owns live grant, occurrence, Run and
installation evidence. Neither replaces this delivery sequence.

Status as of **October 23, 2026**:

| Approved milestone | Verified position | Remaining completion gate |
| --- | --- | --- |
| Exhaustive upstream ledger | The frozen inventory contains 1,710 changes through October 20. Canonical Adam `main` records 328 evidenced dispositions, 1,382 open items and 94 release-backed items after protected [PR #224](https://github.com/gethamster/adam/pull/224) merged at `8913183f3aac1e5a48abc82bd810730c7d8d82ce` with all nine required checks successful. The ledger includes ten verified v0.1.20 release receipts. | Review every remaining item; audit earlier omissions; retain separate collection, review and release progress. |
| Native ports and releases | Adam [v0.1.21](https://github.com/gethamster/adam/releases/tag/v0.1.21) is immutably published and verified at protected source `8913183f3aac1e5a48abc82bd810730c7d8d82ce`, with all nine release files and their attestations verified. Its source passed all nine required checks. A private System consumer compiled all seven native agents against that source with zero compiler diagnostics. | Retain installed System 0.1.4 on its verified SDK20 adoption; keep the private SDK21 compile separate from installed adoption, and continue the remaining cohesive native ports. |
| Modern MCP interoperability | Automated modern client and authenticated server compatibility checks passed, with legacy compatibility retained. | Complete the actual authenticated external-client → Adam → authorized Horde journey, including progress, reconnect, cancellation and durable identity. Report named-client qualification separately. |
| System-owned nightly upkeep | The upgraded installation passed Google SSO and an Argon reply. The owner authorized proposal `73d50100…`, creating finite grant `35b41565-fddd-4c7e-92c1-9520ea763f0f` and routine `97242528-f9e9-4974-a7fa-a18c7a6218af`; Horde maintenance policy revision 2 is registered. PR-only delivery is enabled after the owner approved use of the existing broader GitHub CLI login; the container's `gh` 2.102.0 passed repository/PR reads and an actual check watch. The next natural occurrence is October 24 at 06:00 UTC (October 23 at 23:00 America/Los_Angeles). The old routine remains paused. | Scan and native implementation are ready. Qualify a future Run through the configured four-step `adam-native-pr` template and its first actual PR journey, then complete a natural scheduled occurrence with durable continuation and reporting. No such Run or scheduled occurrence is qualified yet. The grant expires November 21 at 08:00 UTC; automatic merge and package publication remain disabled. |
| System adoption and final acceptance | [System PR #226](https://github.com/gethamster/system/pull/226) merged at `7830e85def64dd681420ddfbfb8fbf652e736634`. The full repository check passed 741 Rust tests, and all seven native Foundry/Argon agents compiled without diagnostics. System 0.1.4 passed the independent audit of all 104 assets and the actual supported upgrade: Google SSO, an Argon reply, new runtime owner state and the old session's 79 unchanged chunks were verified. [System v0.1.4](https://github.com/gethamster/system/releases/tag/v0.1.4) is published immutably; all 105 files are individually verified against their hashes and exact protected source. The installed manifest and asset identities match. The private SDK21 consumer compile does not change this installed SDK20 adoption. | Complete a real nightly occurrence, retain native and external-client qualification holds, and release every applicable item through the frozen cutoffs. |

Disposition counts measure review coverage, not implementation percentage.
Published releases gain item coverage only after their evidence is recorded in
the ledger. Local checks and source pins do not establish System publication or
an installed application upgrade.

### Active delivery sequence

1. **Retain the qualified System adoption.** Adam
   v0.1.20's immutable artifacts and System's protected SDK20 adoption are
   verified. The System 0.1.4 candidate passed its 104-asset audit and supported
   upgrade, including Google SSO, an Argon reply, the new runtime owner and
   unchanged history for the old session. The exact 105-file release is published
   immutably and matches the installed package. Retain the earlier
   SDK19 candidate as historical evidence; reuse qualified unchanged artifacts.
2. **Complete a real nightly occurrence.** The owner authorized the upgraded
   runtime's new finite grant and nightly routine, and Horde policy revision 2
   is registered. Observe its natural 23:00 Los Angeles occurrence, resume each
   batch's original Run after interruptions, and save the completion report.
   No successful scheduled occurrence is qualified yet. The old routine remains
   paused, and its grant, expiry, history and terminal Run remain intact. The
   paired backup passed SQLite integrity and PostgreSQL copy recovery checks;
   the upgrade preserved the old session's 79 chunks. Administrative retirement
   does not qualify the product's authenticated pause operation or transfer the
   old grant. Keep the new November 21 at 08:00 UTC expiry and authenticated renewal flow;
   automatic merge and package publication remain off. PR-only delivery is now
   enabled for `gethamster/adam` against `main` after the owner approved the
   existing broader GitHub CLI login. The reader, maintenance policy, grant and
   budgets are unchanged. The container's `gh` 2.102.0 passed repository/PR reads
   and an actual check watch; the configured four-step `adam-native-pr` template
   still needs a future Run and the first actual PR journey.
3. **Deliver the next dependency-ordered catch-up batch.** The reviewed
   Linear/Notion ownership, approval continuation, Azure/replay and scoped Pi
   filesystem changes shipped in Adam v0.1.20. The next OpenAI/Azure
   history-loaded tool batch merged through [PR #224](https://github.com/gethamster/adam/pull/224)
   at `8913183f3aac1e5a48abc82bd810730c7d8d82ce` after all nine required
   checks passed, with 392 normal tests, instrumented coverage and strict Clippy
   qualified. Canonical receipts record AI SDK #23291 as completed/adapted and
   add ten verified v0.1.20 release receipts. The private System consumer passed
   compilation of all seven agents against the exact protected v0.1.21 source.
   [Adam v0.1.21](https://github.com/gethamster/adam/releases/tag/v0.1.21) is now
   immutably published and verified, including all nine release files and their
   attestations.
   This private compile is not installed SDK21 adoption: the verified System
   0.1.4 installation remains on SDK20. AI SDK #20989
   remains pending for its uncompleted portable behavior, as do the remaining
   hosted-tool and file baselines. The v0.1.22 candidate at
   `5344a189f43d2981e4d6f3c9b8a732250c1fe1ea` has required CI running. Its
   proposed ledger has 329 evidenced dispositions, 1,381 pending and 96
   release-backed items; canonical `main` remains at 328/1,382/94 until protected
   integration. The private SDK22 consumer gate is prepared, with no build or
   adoption admitted yet. Select subsequent work from unfinished ledger items.
4. **Close the remaining acceptance gates.** Complete the actual external
   MCP-to-Horde journey, named-client qualification, remaining native
   installation/readiness checks, and nightly/shipping qualification. Retain
   the completed upgrade and existing-session evidence without treating it as
   proof of every installation path. MCP remains part of the general audit.
5. **Finish the frozen backlog.** Require evidenced dispositions for all 1,710
   items and verified releases and consumer qualification for all applicable
   behavior. Only then advance the review/release watermarks and move to daily
   incremental maintenance.

System targets **0.1.4** for this installation. The isolated qualification already cached an unpublished 0.1.3 package with different immutable source inputs. The installer correctly rejects replacing that version’s manifest. A distinct version preserves the prior package and authored owner for existing sessions while the supported upgrade selects the new runtime. Native catalog entries for the agent, Core helper, Discovery, Runs, Horde and Studio must carry their qualified component identities; historical catalog acceptance alone does not establish adoption.

Independent backlog work may proceed while release checks run. The integration
owner remains responsible for finishing each candidate; worker handoff is not
delivery completion.

### Scope and reporting rules

- Every assignment must name an upstream ledger item or one of the delivery
  gates above, its owned files, its required observable behavior and its finish
  condition. Workers preserve other owners' changes and return tested, reviewed
  commits for integration.
- Supporting work must be necessary to clear a named gate. Fix a demonstrated
  blocking defect or required portable omission within that scope. Record other
  findings in the backlog; do not start a new feature, framework, credential
  system or infrastructure project as an incidental improvement.
- Use existing supported workflows. Batch related changes before expensive
  builds, reuse qualified evidence where inputs are unchanged, and keep resource
  recovery limited to owned disposable outputs. A failed check calls for a
  specific diagnosis and bounded repair, not a broader redesign.
- Keep collected, reviewed, implemented, merged, verified publication,
  consumer-qualified and operational states distinct. Report against these
  milestones, not individual commands, test retries or internal housekeeping.
- Interrupt the owner only for a genuine action requirement: interactive
  authentication, missing scoped access, required independent human review or
  finite authority renewal. Ordinary implementation, validation and protected
  shipping already have authorization. Never bypass a gate to avoid asking.

## Admission and continuation

Use the existing `automation.request` and human `automation.authorize` flow with
`action: agent.invoke`, `intent: routine`, all seven weekdays, and the cadence
above. The ordinary finite grant expiry and renewal flow still apply. Add this
typed marker to the approved invocation arguments:

```json
{
  "upstreamMaintenance": {
    "policyId": "adam-upstream",
    "policyRevision": 1,
    "upstreamRepositories": ["vercel/ai", "vercel/chat", "vercel/eve"],
    "budget": {
      "reference": "OWNER_APPROVED_WORKER_BUDGET",
      "max_model_calls": 200,
      "max_input_bytes": 8388608,
      "max_output_bytes": 1048576
    }
  }
}
```

These example numbers do not authorize spending. The owner must select an
execution budget and grant through the supported flow. Worker budgets are
separate from the routine invocation's scan/supervision budget. No additional
worker-count or task-count cap is introduced.

The maintenance worker marker supports at most 200 model calls, 8 MiB of input,
and 1 MiB of output, aggregated across roots and descendants for one admitted
invocation. Horde must register a matching operator policy and enforces the
smaller admitted budget. These ceilings do not create authority or authorize a
model call. The generic supervisor proposal permits up to 100 calls and 1 MiB
per input/output limit. The installed Adam routine's authenticated grant selects
20 calls, 256 KiB cumulative input and 64 KiB cumulative output per invocation;
the generic ceilings do not increase this grant.

Supervisor byte limits are cumulative for the invocation across root and
specialist calls. Input measures the serialized request context: system, messages, tools, tool
choice, response format, provider options, output-token limit, temperature,
sampling and penalty settings, stop sequences, seed, reasoning, and headers.
Cancellation is control state and is excluded. The native encoder exhaustively
accounts for SDK request fields so a future field requires an explicit decision.
Output measures every serialized successful `ModelStreamPart`, including `Finish`.
These are byte metrics, separate from provider tokens or transport wire bytes.
Each call reserves all remaining output bytes, so concurrent sends within one
invocation wait for confirmed completion or fail closed. A normal bounded-call
`Finish` can settle bytes without inventing token usage. Disconnect, cancellation,
drop, an unknown send, or legacy output without a byte reservation retains its
full charge. Settlement retries reconcile the identical receipt without sending
another provider request; input bytes remain charged after settlement.

Routine grants still expire within 30 days, and one-off invocation grants within
seven days. A longer planning or budget-approval horizon does not extend those
lifetimes. Use the existing human renewal flow for later periods, keep the final
approved expiry as an additional boundary, and never renew authority silently.

The dispatcher derives a snake-case `upstream_maintenance` binding from the
owning approved invocation. Model arguments cannot supply or enlarge it. The
binding carries the exact three source heads, immutable collection cutoff,
policy revision, grant, routine, occurrence, invocation, expiry, and worker
budget. A compare-and-set stores the first snapshot; retries reuse it. New
admission checks the running invocation after source discovery and authorization
locks. A settled supervisor can leave already admitted durable work running
under its separate unexpired authority.

Create one child work thread for each new implementation batch. Resume that
thread's original Run after interruption. Before retrying, reconcile task,
operation, PR, merge, and release identities; a new scan must not duplicate an
unfinished batch. Feedback/retry commands cannot attach a maintenance binding
to an unrelated Run.

## Private authority boundary

Provision a separate random service credential of at least 32 bytes in private
Studio configuration as `FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN`. Configure the same
credential in Horde's operator-owned environment through the policy's
`authority_token_env` reference. Keep it out of repositories, prompts, and worker
environments. Do not use a browser session or model credential for this service.

The read-only callback is:

```text
GET /internal/upstream-maintenance/{policy_id}/authorization
Authorization: Bearer <service credential>
x-upstream-maintenance-invocation: <invocation UUID>
x-upstream-maintenance-occurrence: <occurrence key>
```

It revalidates the owning grant, authorized proposal, actor/project audience,
routine pause, cancellation, expiry, policy revision, and stored snapshot. Its
response is not cached. Horde must compare the returned identities, exact heads,
and cutoff with its admitted binding before effects. Read-only authorization
uses shared locks so the callback can complete while the original dispatcher
holds its organization guard. Revocation and policy mutation retain exclusive
locking.

Register the matching maintenance policy through Horde's operator-only
`maintenance_policy_register`. Scope it to the trusted Adam checkout,
`gethamster/adam`, and `main`. Public ingress remains limited to the existing
OIDC-protected Adam host; keep Horde and this service boundary private. An
explicit private-HTTP policy exception is only for the reviewed installation's
internal route, never a public Horde endpoint.

Horde aggregates worker usage across roots and descendants under the admitted
budget reference. An attempted overrun fences subsequent effects. Unsupported
executors fail closed. Pause, revocation, expiry, and exhaustion fence Run
commands and publication; uncertain effects require reconciliation.

## Collection, shipping, and evidence

The native `upstream-maintenance` skill is available to the knowledge curator and
delivery steward. Within admitted Delivery work, read the immutable binding from
`task_summary.upstream_maintenance.binding`. Write `upstreams` to a JSON file and
convert `collected_until` from Unix seconds to UTC RFC3339:

```sh
cargo xtask upstream collect --heads-file /private/path/heads.json --until <cutoff>
cargo xtask upstream check
cargo xtask upstream report
```

Use `collect --resume` with the same heads/cutoff after an interruption. Collection
follows all pages, partitions capped search windows, reconciles the complete
merged-PR repository connection, and includes default-branch commits without
merged PRs. Retain independent collection, review, and release progress. Partial
receipts remain pending; missing providers/adapters require implementation.
`report --check-complete` must fail while unresolved work remains.

Publication retains repository protections, required reviews, current-head
checks, held-out qualification, and immutable artifact identity. Horde's
Adam-only package-release policy is default-off and requires genuine retained
qualification evidence; operator enrollment must not manufacture it. Preserve
generic human acceptance controls. After a qualified Adam release, update
System's exact dependency pins and qualify its assembled native consumer.

Save each completion report in the owning System work/document record. Include
shipped behavior, source cutoffs, reviewed and release-backed coverage, actual
checks, release links, separate MCP client/server/extensions/named-client status,
and outstanding work. Submission or a green rollout is not completion.

## Qualification status

The implementation has isolated PostgreSQL/HTTP regression coverage for real
scheduled admission, binding replay, wrong identity/service credentials, settled
supervisor continuation, pause, and revocation. The upgraded installation has a
new authenticated finite grant and a registered Horde policy, but no successful
scheduled occurrence has completed yet. The first natural occurrence is October
24 at 06:00 UTC, or October 23 at 23:00 America/Los_Angeles. The new grant expires
November 21 at 08:00 UTC; the old routine remains paused, and its history and finite grant
remain intact.

The frozen inventory begins September 20, 2026 and contains 1,710 records after
independent repository-connection reconciliation recovered an AI SDK PR omitted
by search. Canonical `main` records 328 reviewed, 1,382 pending and 94
release-backed items after [PR #224](https://github.com/gethamster/adam/pull/224)
merged at `8913183f3aac1e5a48abc82bd810730c7d8d82ce` with all nine required
checks successful. Adam [v0.1.20](https://github.com/gethamster/adam/releases/tag/v0.1.20)
is published and verified, and the canonical ledger includes its ten additional
release receipts. AI SDK #23291's adapted behavior is complete in the merged
source. Its private System consumer compiled all seven agents with zero compiler
diagnostics. Adam [v0.1.21](https://github.com/gethamster/adam/releases/tag/v0.1.21)
is now immutably published and verified at the same protected source: all nine
release files, their checksums and attestations matched, and native Darwin and
Linux ARM64 binaries reported version 0.1.21. This compile does not qualify an
installed SDK21 adoption; installed System 0.1.4 retains SDK20. The ledger counts
above remain unchanged until the owning canonical release receipts are integrated.
AI SDK #20989 and the remaining hosted-tool/file baselines remain pending.

System pins Adam 0.1.20 at
[`f347b6dd56a87dda5ce20811a76d3d0d484ead71`](https://github.com/gethamster/adam/commit/f347b6dd56a87dda5ce20811a76d3d0d484ead71)
and Horde [v0.6.50](https://github.com/gethamster/horde/releases/tag/v0.6.50) at
`0726608f97d7dd002c4e9973d1c16c0e15c0e054`. System's protected SDK20 adoption
passed the full repository check and native compilation of all seven agents.
The final 0.1.4 package passed the independent 104-asset/105-file audit, including
80 native payloads and 11 images. Its supported installation upgrade passed
Google SSO, an Argon reply, new runtime-owner checks and preservation of the old
session's 79 chunks. [System v0.1.4](https://github.com/gethamster/system/releases/tag/v0.1.4)
is published immutably with all 105 files. The installed source and asset
identities match the published release.
These results do not qualify every native installation or provider path.

Horde binary and skill archives and the assembled Delivery inputs are qualified.
The routine's scan and native implementation paths are ready. PR-only delivery
is now enabled for `gethamster/adam` against `main` after the owner approved use
of the existing broader GitHub CLI login. The container's `gh` 2.102.0 passed
repository and PR reads and an actual check watch; this is read-only credential
qualification, not an actual PR publication. The reader credential, maintenance
policy, finite grant and budgets are unchanged. A future Run through the
configured four-step `adam-native-pr` template, its first actual PR journey and
the first natural 23:00 America/Los_Angeles occurrence remain pending. Automatic
merge and package publication remain disabled pending the owning Decision and
shipping qualification. Later policy changes cannot enlarge a Run's pinned delivery
authority or add another inference allowance.

Automated modern MCP client and authenticated server compatibility remains
qualified with legacy behavior retained. The actual authenticated external
client-to-Adam-to-Horde journey, progress/reconnect/cancellation and durable task
identity, extensions and named-client qualification require their own evidence.
Preserve all existing [installation readiness gates](readiness.md).

## Installation connection inputs

Use the compiled `discover` component's separate backend project and the
[System-owned connection enrollment](setup.md#connecting-a-registered-component-to-studio)
before creating the owning Studio project. Registering an Adam checkout in Horde
alone does not change Studio's repository catalog or the bridge's credentials.
Preserve the existing System project and its history.

The private installer `--config` JSON can explicitly supply
`FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN` as 32–4096 printable ASCII bytes. Installation
and refresh pass that credential only to Studio; it is absent from the native
model environment. Omitting it on refresh preserves the existing Studio value.
An invalid explicit value fails without printing it. This configures the callback
boundary only. The matching Horde authority credential reference, policy,
repository scope, approved budgets, finite grant and routine remain separate
owning enrollment steps. No authority is created or renewed by supplying a token.
