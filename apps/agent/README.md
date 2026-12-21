# System agent

Chief is System's conversational coordinator, implemented as an ordinary native
Adam application. It does discovery work itself, using task-focused skills, and hands
delivery to threads. Studio owns identity, permissions, workspace data, knowledge and
continuing work; System runs thread delivery in OpenShell sandboxes; Releases verifies promotion; Signals
supplies findings. This application has no direct access to those products' databases.

System is the sole development source for this application, under `apps/agent`.
The [shared engineering guidance](docs/guidance.md) is canonical here and is also
packaged for external agents through the System plugin.
From this directory, build and validate with `./scripts/check.sh`. Start the generated native binary
with `target/debug/system-agent serve --port 17511` after configuring its private
Studio connection and model execution profile. Use Adam's normal durable runtime
storage; a model session has no unrestricted shell or file-writing tools.

Configuration is operator supplied, never model selected. `SYSTEM_AGENT_PROFILE`
is `studio` or `local`; `SYSTEM_AGENT_MODEL_PROVIDER` and `SYSTEM_AGENT_MODEL_ID`
select the execution profile independently of user and connector identity.
OpenRouter (`openrouter`) and Tuara (`tuara`) use separate native Chat
Completions providers and preserve the exact model ID. OpenRouter defaults to
`openai/gpt-oss-120b`; Tuara retains `google/gemini-4-argon`. In OpenShell,
connect them through **Settings → Personal → Inference** (or **Settings → Instance → Inference**). Choose a recipe from the Provider
Library, then **Just me** or **Entire instance**. The gateway owns the credentials;
the sandbox receives only provider references. The same connection flow covers
Claude, Codex and Cursor subscriptions, API keys, and cloud credentials. See the
[provider connection contract](../studio/server/examples/THREAD_MINION.md#provider-connections)
for scope, refresh and migration behavior.
Selecting a provider chooses its credentials; the packaged execution profile
still chooses the runtime model. Host installation inputs use
the same key names and migrate existing `STUDIO_TUARA_API_KEY` input forward.
`ADAM_STUDIO_TOOLS_URL` points to Studio's private owning adapter and
`ADAM_STUDIO_SERVICE_SECRET` is a separate service credential. Studio and the
application must agree on organization execution routes and application revision.
Set `SYSTEM_AGENT_NATIVE_BUDGETS=1` to enable approved continuing model work.
Studio reserves each call durably and enforces its deadline and input/observed
output byte bounds. These byte bounds do not cap provider billing or hidden
generation. Strict token budgets require a qualified provider supporting exact
input counting and an enforced output ceiling; unsupported providers fail closed.

See [configuration](deploy/runtime.env.example) for variable names and
[contracts](docs/contracts.md) for authority and operation boundaries.

Email is an optional organization connection. Studio must configure its
verified connection, member and thread mappings before the native adapter
admits work. Email requires authenticated TLS IMAP/SMTP, a readable Sent mailbox,
and a trusted receiving MTA that strips forged authentication evidence and
validates aligned DMARC. Incoming email is staged as proposed input; the mapped
member must confirm the exact message in Studio before agent execution. A sender
address or DMARC result cannot supply member authority. See [email confirmation](docs/email.md).
Uncertain outbound results are reconciled against their original identity.

Keep `SYSTEM_OBSERVATION_SPOOL` on a private persistent host volume: native hooks
record bounded metadata there before attempting Studio delivery. This spool
contains no conversation text and does not replace Studio's durable work records.

Local completion is tracked in [qualification](docs/qualification.md). Builds and
mocked boundary checks do not prove real model, provider or delivery journeys.
Cloud deployment is outside this implementation.

Build an installable native archive with `./scripts/package.sh` from the reviewed
clean source. The package includes its executable, authored and frozen compiler
snapshots, exact SDK/source/platform identities and a hash-verifying launcher.
See [native packaging](docs/native-package.md) for qualification, private runtime
state and owning application revision requirements.

## Repair a failed task requirement

During an enforced delivery, the worker sends a confirmed failure of a mandatory
requirement back to the same coding session. The session receives the requirement,
the failure condition and a summary of behavior to preserve from the approved scope.
For older snapshots without that text, it receives requirement numbers.
A matching failure counts even if only part of the evidence was collected.
The worker sends the collection status and exit code when available. It keeps
check output and notes out of repair requests. The session can rerun the check.
Ordinary checks and contract repairs share two attempts. The worker checks the
revised code against the original frozen scope before it can finish.

If Verdict needs more evidence to decide, the worker repeats the check once
on the same revision. A tool failure or an untrusted result stops delivery. An unclear
requirement goes back to a person for a decision. A changed requirement needs a
new approved version. Report-only results and review-time rechecks cannot start
a coding session. Screenshots still follow the existing evidence workflow.

## Compare behavior during review

When a reviewer selects an accepted decision, Studio reads its pinned and current text. It drafts requirements and suggests possible existing checks. Sending the draft asks Chief to confirm coverage. It grants no approval. Chief reviews the conditions and proposes a separate contract revision for uncovered intent. The implementer cannot approve a weaker requirement.

Projects with a decision table can add scoped model checks through a compatible Verdict runner. Keep application checks alongside them. A counterexample describes an input that violates a rule in the table. Reproduce it against the application before attributing a production failure. An unreachable output requires investigation. A new contract version needs its own approval and freeze.

An approved check can share one comparison with reviewers. If two trusted, deterministic builds read JSON on standard input, give Verdict a normal public example and let it generate variations. Run the builds in a disposable environment. The check must establish that the builds match the base and reviewed commits. The runner supplies `VERDICT_REVIEW_OUTPUT` and `HAMSTER_VERDICT`. For example, before the required check runs, use the following optional step.

```sh
if [ -n "${VERDICT_REVIEW_OUTPUT:-}" ]; then
  result=0
  "$HAMSTER_VERDICT" discover "$old" "$new" --seed example.json \
    --revisions "$base" "$head" --attach >/dev/null || result=$?
  if [ "$result" != 0 ]; then
    echo "The behavior comparison is incomplete or unavailable." >&2
  fi
fi
```

Omit `--seed` for common inputs. The report contains public inputs and outputs. Reviewers can choose either result or supply another one. Only a confirmed request asks Chief to propose a contract revision. The existing contract stays frozen.

Use the following alternative for a custom observation program. The managed runner supplies a temporary destination in `HAMSTER_BEHAVIOR_REPORT`. Use one writer per managed run. Give the same trusted probe the exact base and head commit IDs. The probe must look up each revision, run the same safe inputs and return deterministic observations. It must never include credentials or private data. For example, a check that has already obtained the two revision IDs can use this step before it checks the required outcome.

```sh
if [ -n "${HAMSTER_BEHAVIOR_REPORT:-}" ]; then
  result=0
  "$HAMSTER_VERDICT" compare "$base" "$head" --probe ./compare-public-cases --json > "$HAMSTER_BEHAVIOR_REPORT" || result=$?
  case "$result" in
    0|2) ;; # Include unresolved inputs when comparison is partial.
    *) echo "No behavior comparison is available." >&2 ;;
  esac
fi
```

The check must decide success separately. A changed value alone does not establish failure. Studio keeps the decision and the comparison separate. The report is optional and limited to 64 KiB within the existing evidence budget. Studio displays observations only when both revisions match. An unavailable comparison says nothing about whether behavior changed. The runner supplies the same executable it used to run the checks in `HAMSTER_VERDICT`. No probe runs automatically on an untrusted checkout.

## Runtime roles

`system-agent` contains separate Discovery and Delivery definitions. An owner-
prepared workspace binding selects Discovery; a thread binding selects Delivery.
Delivery mounts only the shared policy
extension, which adds instructions and no tools, and requires a valid thread
binding before execution. Without a binding, the ordinary service runs
Discovery. `SYSTEM_AGENT_ROLE=delivery` selects Delivery for offline compilation
and inspection; a runtime override cannot contradict a prepared binding.

Generic-guest runtime bundles contain one `bin/system-agent` plus the separate
`chief/.adam` and `minion/.adam` compiler outputs. The bundled entry script must
launch that executable for either role; the lifecycle owner continues to pass
`chief` or `minion` to select the matching compiler output. Old bundles carrying
a separate `bin/system-minion` must be rebuilt before deployment.

## Sandbox runtimes

The lifecycle owner and the OpenShell tool backend select between two operator-owned
runtimes behind the same authenticated sandbox-access endpoint. `standard` uses the
normal OpenShell driver; `docker` uses the Kata adapter. The requested runtime is an
authenticated routing input, never a caller-supplied gateway URL. Stored runtime and
sandbox identities continue to govern execution, preview forwarding and cleanup.
Records written before runtime selection remain on `docker`. The tool backend
restores each generation's recorded image and workload-template version after a
catalog update, verifying them against its existing gateway UUID and provenance.
Promotion records pin the destination workload before creation so retries retain
that same version. Preview forwarding to a sandbox without an owner binding still
requires an exact currently configured image/template/version tuple; older versions
need an approved configured tuple. An owner-bound sandbox needs only a digest-pinned
image from a repository its owner template enrolls, so it stays previewable after
a new build in the same repository.

New owner placements use `standard` when both `--standard-policy` and
`--standard-workspace-policy` are configured. The existing `--policy` and
`--workspace-policy` remain the Docker policies. Tool sessions use the ordinary
`SYSTEM_AGENT_OPENSHELL_{IMAGE,WORKLOAD_TEMPLATE,WORKLOAD_TEMPLATE_VERSION}` pins for
the standard runtime and the corresponding `SYSTEM_AGENT_OPENSHELL_DOCKER_*` pins
for Docker. Installations without the second catalog retain their existing Docker
behavior until provisioning supplies both catalogs.

The normal image's Docker wrappers request a move only when an actual CLI invocation
needs the daemon. Help and version queries stay in the normal sandbox. A Docker
request preserves the session or thread identity and moves `/sandbox`, including
hidden files, Git state and file modes, to a new Kata sandbox. The owner or tool
backend journals the source, destination and creation operation before dispatch,
quiesces controlled work, verifies the transferred archive and destination runtime,
then commits the active sandbox. A failed transfer retains its source and discards
its owned, uncommitted destination before retrying. A transfer that an owner restart
cut short retains both and copies into the same destination again. A completed move
stays on Docker.

A move restarts processes; it does not transfer memory. Standard thread entries and
coding harnesses run under the workspace helper's process controller so quiescence
can cancel their exact process groups. Unmanaged background processes that cannot
be proved stopped cause the move to fail closed. Raw Docker SDK clients and other
unwrapped executables are outside CLI detection.

Bash calls in Discovery and Delivery keep private, fsynced receipts under
`/sandbox/.system-minion/commands`, keyed by the stable session and tool-call IDs.
A repeated call returns its saved result; an interrupted call returns its retained
output and an interruption result without executing again. A new tool-call ID may
intentionally run the same command. Validation calls use the same receipt boundary;
coding sessions retain their existing operation-ID receipts and native session
records. This prevents a runtime move from blindly replaying earlier side effects.
The agent receives the interruption and decides how to continue from the preserved
workspace. Transferred source sandboxes remain recorded until ordinary lifecycle
cleanup verifies their removal.

The owner saves the original promotion create request before admission and records
its admitted UUID before readiness, import, or deletion. Retry uses that same request,
including its policy and command, even after configuration changes. A name alone
does not establish ownership. An old intent with neither a saved request nor a recorded
UUID requires recovery and does not authorize target deletion. A recorded UUID remains
eligible for existing guarded exact-target cleanup without replaying a saved request.

A move whose copy failed discards only its owned, uncommitted destination. A move that
an owner restart cut short keeps its destination and copies into it again when all of
these are true: the destination's UUID is recorded and the provider shows that UUID
under its name, placed and not failed, completed or deleting; no deletion of it is
journaled; it was planned for the installed workspace image; and no copy into it has
failed. The import replaces every workspace file, and the copy is compared with the
source before commit, so files from the cut copy cannot reach the result. An attempt
that ends because the source is not ready, or because Access refused a call at its rate
limit, leaves the destination as it was and does not count as a failed copy. Only
the error of the step that failed decides this, not the error of the source recovery
that follows. The transfer notes a failed copy beside the owner's records at the moment
it fails, so the destination is discarded even if the owner stops before it records
the failure. The
destination image's own definitions are kept in the workspace under a name the helper
excludes from export and import, so a destination that restarts between two copies
keeps them.

Quiescence ends the source's main process while its container keeps running. A provider
refuses to start such a sandbox, and the gateway then holds it in `Starting`, where it
accepts neither a start nor a stop until its start deadline (30 minutes by default). The
owner therefore stops a source whose main process ended before it starts it again. For
a source that is already held in `Starting`, the attempt ends at once and is tried again
every 30 seconds.

Cleanup requires
the exact authoritative source to remain present and not be deleting. Transport errors
retain the deletion journal. Acknowledgement alone does not permit a new physical name
or create identity. Only confirmed absence permits a new name and immutable request.
Workspace image retries follow the same rule, and stale targets never become current.
Committed destinations are not promotion cleanup candidates.

Workspace archives stream through bounded RPC frames with independent response drains.
A complete export preflight gates image and capability moves from a serving source
before the old-binding fence; it is not a prerequisite for ordinary lifecycle loss
and recovery of a missing, deleting, stopped, or persistently failed sandbox.
Final frozen export and destination verification remain mandatory. This preserves
the helper's existing limits; it does not expand them or establish native
cancellation acknowledgement.

Predecessor compute cleanup and owner-reported failed-start details take effect only
when the tenant's owner runs a build containing the fix; an owner on an older build
is unaffected.


## Rotate a running sandbox's proof key

Install the matching Studio and owner release before invoking this maintenance
command. Stop the ordinary owner process, retaining its runtime directory and
all sandbox disks. The command takes the same exclusive runtime lock and uses
the same private owner OIDC identity and normal owner configuration arguments:

```sh
system-agent minion-owner rotate-proof \
  --subject workspace:<project-uuid> \
  --expected-binding <current-binding-uuid> \
  --expected-generation <current-generation> \
  --sandbox-id <current-sandbox-id> \
  --request-id <new-operation-uuid> \
  <normal-owner-configuration-arguments>
```

For a delivery thread, `--subject` is its UUID without `workspace:`. Keep the
request UUID and all arguments for retries. Studio revokes the exact old binding
and assigns that request UUID to the next generation's binding; a different
current binding, generation or disk is refused. The owner immediately stops and
starts the same sandbox, installs P384 directional proofs, verifies the served
binding and publishes readiness. It never waits for quiet, restores an older
checkpoint over the disk, or allocates a replacement sandbox. Shared encryption
roots and durable principals remain unchanged.

After success, restart the ordinary owner with its original configuration. On
failure or interruption, rerun the exact command before restarting normal
reconciliation: the persisted maintenance intent fences that generation until
completed. The result contains only operation, binding, generation and sandbox
identifiers. The command needs both the new Studio lifecycle implementation and
the new owner executable; an image rollout or an owner restart alone does not
rotate an existing guest generation.

If another owner or administrator advanced the generation before this request
committed, invoke `abandon-proof` with the same request and owner arguments.
It clears only a locally prepared intent, and only after authenticated Studio
status proves a later generation superseded it. A current request, an unchanged
generation, or an unavailable server retains the intent; retry `rotate-proof`
instead. This prevents a delayed original request from committing after abandon.

This command does not scan stopped tenants. A normal suspended wake creates fresh
P384 keys, but an old `starting` generation can still be adopted by the existing
owner reconciliation. Inventory and explicitly rotate those bindings before
resuming such a tenant; restarting its owner alone is insufficient.
