# Adam upstream maintenance

System owns the calendar routine, human-approved grant, work threads, continuation,
and completion report. Adam owns its implementation and upstream ledger. The
native System application uses Adam and OpenShell; source collection or a System
release does not require publishing an unrelated Horde repository.

The approved routine's actual stored schedule, scope, budget, and expiry are
its authority. Documentation does not renew or enlarge that grant. Report when
work completes, fails, or requires human action; stay quiet while nothing changes.
Read the owning System records for live status rather than inferring it from old
candidate histories.

## Execution boundary

New delivery uses native team delegation. Fresh legacy Build requests are rejected,
including from upstream-maintenance work; its former native Run shims are absent.
The retained Run adapter supports historical reads and exact recorded-request
reconciliation. The operator policy and callbacks below describe that retained
authority, not permission to start new legacy work. Before moving unfinished work to a
new execution path, reconcile its original request, Run, grant, and receipts.
Do not rename or redispatch a committed operation to make a migration appear done.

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
invocation. The retained Run backend requires a matching operator policy and
enforces the smaller admitted budget. These ceilings do not create authority or authorize a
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
Studio configuration as `STUDIO_MAINTENANCE_AUTHORITY_TOKEN`. Configure the same
credential in the retained Run backend's operator-owned environment through the policy's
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
routine pause, cancellation, expiry, policy revision, and stored snapshot. The
routine retains its historical approval revision. Each callback obtains a fresh
organization context and checks current permissions transactionally; unrelated
authorization changes do not invalidate or renew the approved grant. Its
response is not cached. The admitted executor must compare the returned identities, exact heads,
and cutoff with its admitted binding before effects. Read-only authorization
uses shared locks so the callback can complete while the original dispatcher
holds its organization guard. Revocation and policy mutation retain exclusive
locking.

For a retained Horde Run integration, register the matching policy through its operator-only
`maintenance_policy_register`. Scope it to the trusted Adam checkout,
`gethamster/adam`, and `main`. Public ingress remains limited to the existing
authenticated System ingress; keep the Run backend and this service boundary private. An
explicit private-HTTP policy exception is only for the reviewed installation's
internal route, never a public Horde endpoint.

The retained Run backend aggregates worker usage across roots and descendants under the admitted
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
checks, qualification, and immutable artifact identity. The retained backend's
package-release policy is default-off and requires actual qualification evidence;
operator enrollment must not manufacture it. Preserve
generic human acceptance controls. After a qualified Adam release, update
System's exact dependency pins and qualify its assembled native consumer.

Save each completion report in the owning System work/document record. Include
shipped behavior, source cutoffs, reviewed and release-backed coverage, actual
checks, release links, separate MCP client/server/extensions/named-client status,
and outstanding work. Submission or a green rollout is not completion.
