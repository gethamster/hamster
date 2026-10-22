# Adam upstream maintenance

System owns the calendar routine, human-approved grant, child work threads,
continuation, and completion report. Adam owns its implementation and provenance
under `docs/upstream/`; Horde owns coding execution and publication policy.
The daily cadence is **23:00 America/Los_Angeles**. Report when work completes,
fails, or needs human action; remain quiet when nothing changes. Historical
catch-up can span nights. There is no separate morning reporting timer.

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
model call. The separate supervisor proposal retains its ordinary limits of
100 calls and 1 MiB per input/output limit; an owner can approve smaller values.

Supervisor byte limits are cumulative for the invocation across root and
specialist calls. Input measures the serialized request context (system,
messages, tools, tool choice, response format, and provider options); output
measures every serialized successful `ModelStreamPart`, including `Finish`.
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
supervisor continuation, pause, and revocation. These fixtures do not establish
an installed nightly occurrence. The historical frozen inventory begins
September 20, 2026 and contains 1,709 records through its original October 20
cutoff. Independent repository-connection reconciliation recovered an additional
AI SDK PR omitted by search, bringing the inventory to 1,710. Verified immutable
Adam [v0.1.15](https://github.com/gethamster/adam/releases/tag/v0.1.15) and
[v0.1.16](https://github.com/gethamster/adam/releases/tag/v0.1.16) establish
release-backed coverage for 52 items; most behavioral reviews remain open.
System adopts immutable Adam [v0.1.18](https://github.com/gethamster/adam/releases/tag/v0.1.18)
at `95fde1aedb94ae28360b797cb08ec44f8d270bb5` and Horde
[v0.6.50](https://github.com/gethamster/horde/releases/tag/v0.6.50) at
`0726608f97d7dd002c4e9973d1c16c0e15c0e054`. These are qualified component
inputs; assembled consumer and installed nightly qualification remain separate.
Horde binary and skill archives are qualified; local OCI pull/read is unqualified,
so Delivery composition uses those archives with the owning container recipe.
The routine can scan, implement, and open protected PRs with automatic merge and
package publication disabled while Decision qualification remains incomplete.
Later policy changes cannot enlarge a Run's pinned delivery authority. This does
not qualify autonomous shipping or add another inference allowance.

The assembled native consumer, an active nightly occurrence, and an external
MCP-to-Horde journey remain unqualified here. Preserve all existing
[installation readiness gates](readiness.md).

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
