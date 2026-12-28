# Thread delivery inside OpenShell

The `system-agent` executable runs the Delivery role for each managed thread
inside its own persistent OpenShell sandbox. The top-level System MCP bridge stays on the host.
System keeps messages, questions, bindings and suspension receipts in Postgres,
outside sleeping sandboxes. See the [agent integration contract](../../../../docs/agent-integrations.md)
for the current runtime boundary. This example describes local placement, not release qualification.

## Boundaries

| Process | Placement | Authority it holds |
| --- | --- | --- |
| Studio/API fixture (`local_team`) | host | System grants and identity provisioning |
| Top-level Chief (`system-agent serve`) | host | MCP bridge and renewable runtime identity |
| Lifecycle owner (`system-agent minion-owner`) | host | Renewable sandbox-owner identity; no gateway credential |
| Callback relay (`system-agent system-relay`) | sandbox loopback | Bounded callback queue; no host credential |
| Delivery role (`system-agent` through the `system-minion-entry` shell launcher) | thread sandbox | One generation's session context |

System registers a persistent Delivery principal for each thread and records
short-lived Zitadel tokens against the current binding and generation. The host
owner obtains those tokens, polls the guest's loopback relay through an
authorized ForwardTcp tunnel, and attaches the matching token before forwarding an
allowlisted callback to System. The guest never receives host service credentials
or the ability to choose a System origin.

Callbacks carry `x-system-minion-binding`. System checks the agent principal,
issued token, live generation, conversation, actor, grant and capability. A newer
generation or acknowledged suspension revokes the previous execution authority.
The existing generation-specific session assertions remain in this candidate;
they do not replace the principal and generation checks. Minion-placed
conversations never fall back to the host runtime.

Lifecycle: `requested → starting → active → suspend_requested → quiesced →
suspending → suspended`, then a delivery records one wake request. The minion
checkpoints and calls `team.suspend` once, at the end of its turn. System records
that ask and moves it to `suspend_requested` once no preview of the thread has been
used for 10 minutes, or at the latest 60 minutes after the ask; a delivery before
then withdraws it. System also asks for a generation a preview woke with no message
to run, and requests suspension of any thread whose runtime never asks, including
failed or blocked threads that saved no draft, 70 minutes after its last message,
completion and preview use or 60 minutes into a preview's hold. It also waits
70 minutes after the generation's last change of checkpointed code or end of a coding
turn, whichever is later. A live coding
process reports about once a minute through the existing supervisor watcher,
independently of checkpoint capture. Each report gives the size of the session's
output, except for Cursor, which prints only at the end of its turn; each Cursor
report counts as progress. So a hung Cursor session still holds its thread's slot
until it exits, a member stops the thread, or the thread is archived. A coding run's protection is a lease that only progress renews for 70
minutes: a new turn or state, output that grew, or a checkpoint of changed code.
A report of a live process whose output did not grow, or a re-commit of unchanged
code, says that the process is alive. It does not renew the lease. A live run that
shows no progress for that long can be stopped; its files are kept and a retry
wakes it.
A missing terminal callback cannot block suspension forever. Failed terminal
reports are retried, including attempts already ended when the watcher starts.
System observes the finished turn from Adam history before allowing the stop;
validation within that turn must finish too. A thread whose history cannot be
read is not stopped. A thread whose turn is still running is not stopped while
it shows signs of work; a working turn is never stopped.
A hung turn does not hold a thread, except a hung Cursor session: each of its
reports counts as progress, so neither the stall recovery below nor the idle
backstop above can fire while it is alive. A thread is silent when it shows no sign of
work for 45 minutes: no copied history event, no change of saved code and no coding
progress since the generation started. While a coding session of the generation
runs, history events do not count: the minion only waits on the session, so
the session's progress decides. When work is running and its thread is silent,
System records the generation lost. The owner then restarts the same sandbox with
the installed agent and its files, and the thread continues from the recovery
notice. After three such restarts in six hours System blocks the work for its
owner and restarts nothing more. When work is not running and its thread is
silent, a stop no longer waits for the turn: the sandbox stops with its files,
and the next message wakes a new generation.
A preview in use holds its running unit for at most 60 minutes.
The owner acknowledges, stops exactly that sandbox and records `stopped` after
checking the adapter's sandbox identity and stopped result. The adapter can
also report an absent sandbox as stopped; this is not exclusively a directly
observed provider phase. Admission holds every message from `suspend_requested`
until then. A retained stop preserves the disk, including uncommitted files;
without a saved checkpoint it does not protect against later provider disk loss.
Failed and blocked threads keep their disk; a completed thread without a kept
preview is retired as before.
Each wake activates the next System generation on the retained sandbox, without
restoring an older checkpoint over its files. System refuses stale or concurrent
activations, and the owner holds an exclusive lock on its runtime so a second
owner cannot start. A failed thread remains failed until retry; suspension alone
never retries it. A blocked thread stays blocked across a recovery: its
continuation waits for the retry that unblocks it, and a thread no retry can
continue gets none. Only a delivery that spent its retry budget is sent again by
the recovery itself. Already queued deliveries and `team.retry` wake the thread
without Chief execution, though a new composer reply to blocked work can still
require Chief routing.

After each provider start the owner first delivers the installed release's agent
(`apps/agent/src/sandbox_owner/agent_bundle.rs`): images carry only the operating
system, toolchains and dependency caches and declare an image contract in
`/usr/local/share/system-sandbox/contract`. The sandbox command waits for the owner
to place the agent bundle the release packaged beside the owner
(`<package>/sandbox/agent.tar.gz`, built by `apps/agent/scripts/sandbox_bundle.py`)
in `/sandbox/.system-agent`, read-only, verifies every file against the bundle
digest and the contract, and runs the delivered entry (`apps/agent/sandbox/entry.sh`).
When the Agent build was given an `oss-verdict` artifact input, the bundle also holds
that executable at `/sandbox/.system-agent/bin/oss-verdict`. It is not on the
validation `PATH`, so a scope names it by that full path.
The bundle stays in `/sandbox` across restarts and is uploaded again only when the
installed digest differs. A restarted or replacement sandbox therefore always runs the
agent installed now, and a new or woken thread starts with it at once. A running thread
keeps the agent it started with until its next start: threads are short and stop when
settled. The always-on team workspace moves to a newly installed agent once Studio has
seen it quiet for five minutes (`quietSeconds`, the signal idle stopping uses): the owner
ends that generation and reboots the same sandbox in place, keeping its files and Chief's
sessions, so no Chief turn is interrupted. Activity is a message, a workspace callback, or
events that a session produced (Studio copies them every two seconds). Reading is not
activity: neither Studio's transcript copy itself nor a browser that keeps a conversation
open. A turn counts as quiet only when it produces no event and makes no callback for five
minutes, for example one command that runs that long. So the owner first asks the agent
whether a command is running, and again right before it ends the generation, and waits
for it, at most until 35 minutes after the agent's last call (the agent itself stops a
command after 30). A process that a command left running does not count, and an agent that
does not answer, or does not say, holds nothing back. A workspace that is never quiet
moves after 24 hours on an agent that is no longer the installed one, the limit a
workspace behind the installed image has; that interrupts the turn in progress. The image's `/usr/local/bin/system-agent` runs
the delivered agent as its child, so the policies' binary rules still name that path.
During an update, a thread on the earlier agent sends no periodic live reports,
so only its checkpoints renew the lease between coding operations; a thread
without a repository has no checkpoints.

A release also changes the application revision in the organization execution grant
(`execution.json`). The agent in a generation accepts only conversations signed for the
revision it booted with, so the owner reports that revision when it activates a workspace
generation (`applicationRevision` in `workspace_activate`). Studio records it on the
generation's binding, signs for it while that binding is active, and returns it in the
workspace's desired state. While Studio returns the revision a generation booted with,
the owner keeps that generation serving when only the revision changes, or the revision
and the host Agent's address (`runtimeUrl`, which no sandbox uses and a Standalone install
moves with each Agent revision); it takes the current grant with its next generation,
usually the agent upgrade above. The conversations of such a workspace take the
organization's current owner (`runtime_url` and revision) within five minutes and keep
their sessions, so they hold no retained Agent (`current_owner.rs`). A change to an
organization, tenant, project or application, or a generation Studio signs no such revision for (an owner or a Studio from
before this report), still ends the generation at once with "organization execution
grant changed".

A new team-workspace image alone replaces no workspace: its digest changes on every
build. A workspace is copied into a sandbox from the installed image only when the
workspace image revision changes (`apps/agent/src/sandbox_owner/workspace/image.rs`): the
sandbox contract the installed agent needs, or the declared `WORKSPACE_IMAGE_REVISION`,
which a change that running workspaces must receive raises. The owner then ends one
workspace at a time, each once it has been quiet for five minutes, or after 24 hours if
it is never quiet. A workspace recorded with an image digest, or with no revision, is
taken to be at the installed revision.

No agent or binary update replaces a workspace. An update stops the sandbox and starts
the same one again, with its disk. When that start finds no room in the cluster, or does
not finish in the gateway's `image_preparation_timeout_seconds`, the owner keeps the
sandbox and starts it again: at once when room frees while the start is queued,
otherwise after 5 seconds, doubling to 5 minutes, for as long as it takes. After 90
seconds, or at the first start that ended, it reports `workspace_start_status` `failed`
with `capacity` or `provisioning_timeout` and the next attempt, and Studio tells people
that Chief's workspace waits to start and why. The owner still creates an empty
workspace in place of the old one when:

- the cluster no longer has the sandbox;
- the volume behind its disk no longer exists, for 3 minutes;
- the sandbox fails to start for another cause for 15 minutes, or has failed after three
  generations ended with an error, and no agent update is under way that could be that
  cause. After one takeover the next waits 30 minutes, doubling to 4 hours, until a day
  passes without one.

Each time an empty workspace takes over from one an agent started in, the owner records it
and alerts (`workspace_replaced_empty`); the second takeover within a day also alerts
`workspace_replaced_repeatedly`, once. The old disk stays. Only a sandbox this owner
created and never began to boot (`neverStarted`) is deleted without a copy.

A thread's sandbox that waits to start is kept in the same way
(`apps/agent/src/sandbox_owner/delivery/start_wait.rs`): while no machine takes it, while
the gateway refuses the start for a limit of its own, and when the start ends in a timeout.
After 90 seconds without a machine the owner tells Studio so about once a minute
(`machine_wait`), and the thread says that it waits for a free machine, without a time.
After 10 minutes the owner alerts once (`thread_waits_to_start`). A move to Docker or to a
larger size whose new sandbox waits is no failed copy, and the old sandbox stays. After an
hour without a machine the move ends (`thread_move_without_a_machine`): the owner deletes the
new sandbox, starts the old one again with its files, and does not try that kind of move
again for 24 hours. A thread's sandbox is replaced
when the cluster no longer has it, when the volume behind its disk no longer exists for 3
minutes, or when it fails for another cause.

Then the owner uploads the generation's boot: `binding.json` first, the ready marker
(the generation) last. The entry consumes a boot once the two agree. A boot already
in `boot/` when the sandbox starts is an earlier generation's upload that no entry
consumed, so it is discarded before delivery; an upload still in progress is kept. The
agent's `/internal/minion/health` route reports the binding it loaded and, as
`runningCommands`, how many shell commands are running. The owner
reports a generation ready only when the binding the entry moved into
`current/binding.json` is the generation's own; otherwise it clears the unconsumed
`boot/` and reports the generation lost. Both checks exist for now: thread images
older than the route cannot answer it, so the owner moves to the route only once
every thread image serves it.

## Run it

`cargo dev` (see `apps/cli/README.md`) builds the images and runs the whole stack,
including sandbox access, the owner and the sandbox loopback relay. To run the
owner by hand against another stack:

```sh
SYSTEM_SERVICE_IDENTITY_FILE=<private sandbox-owner identity JSON> \
system-agent minion-owner --runtime <private dir> \
  --sandbox-access <access origin> --workspace <tenant> [--sandbox-access-ca <CA PEM, required for https>] \
  --policy <thread-minion.yaml> --workspace-policy <team-workspace.yaml> \
  [--model-provider <installation provider>] --system-url <studio origin> \
  --ingress-listen <addr:port> --ingress-url <owner ingress origin>
```

The owner is the only component that places sandboxes. Its placement trait
(`sandbox_owner/placement.rs`) has one implementation, OpenShell through sandbox
access. Each call carries the owner's token and the Studio context of the thread
(its conversation and starter) or team workspace (the project and System's placement
actor); access admits only the operator-pinned image and policy pairs and asks
Studio to authorize the exact `tm-`/`tw-` name. Images and resources come from the
`thread-minion` and `team-workspace` templates access enrolled; both images are built
by `sandboxes/environments/Dockerfile` and carry no agent (see delivery above). Studio reaches each environment at
`<ingress>/sandboxes/<name>/`; the ingress forwards only requests carrying a Studio
assertion valid for the current generation. The owner deletes a replaced workspace
environment once its successor serves only when the successor holds a verified copy
of its files; any other replaced workspace keeps its disk, stopped. After 7 days it is
reported once (`kept_disks.rs`), and still kept until a person decides: in a notice that
names it (`workspace_disk_uncopied`), or, when its sandbox is gone or could not be looked
up, in one summary with the count (`workspace_disk_unchecked`). Neither opens an incident.
Its entry stays in the owner's record, because it names the disk. Each notice covers the
installation and comes at most once a day; the owner's journal lists every sandbox. It retires finished threads: completed ones once their previews go
idle, and stopped ones at once, in any phase. Where the tenant's sandbox quota
bounds thread sandboxes, Studio hands the owner no start beyond that budget
(`team_work::capacity`): the thread stays queued until a slot frees, and a new one
needing a kept slot first retires the completed thread kept longest.

A member who may execute a thread stops its work for good with Studio's `stop`
command or System MCP `update threads/<threadId>/cancellation` (`team.stop`). The work becomes
`stopped`, its unsent deliveries are withdrawn (`failure_code='stopped'`), its coding
sessions are interrupted and its bindings revoked, so the runtime's callbacks are
refused at once; the owner then retires the environment, and an activation for a
stopped thread is refused. Delivered messages and the thread's history stay. Without
it, a thread no agent completes is recovered and re-dispatched for as long as its
sandbox keeps being lost. When Studio records the merge of a thread's change while the
thread still works (`team_work::end_merged_in_tx`), that work ends in the same way, with
no member's `execute` check, its deliveries withdrawn as `failure_code='change_merged'`,
and the thread reads Merged.

The runtime directory holds `execution.json`, the owner's records
(`owner-state.json`) and its credential-free journal (`owner-journal.jsonl`).
Images contain `/usr/local/share/system-minion/{source,binary}.sha256`.
Legacy `credentials/<member>/` files are migration inputs, not the storage path
for new provider connections.

Under `cargo dev` with an installation model (Bedrock or OpenRouter) the authored agent
reaches it through the owner's relay to the stack's model broker
(`SYSTEM_AGENT_MODEL_BROKER_URL`); the workload never receives the provider credential.
Without one, it uses the provider connected in Studio, as on a Standalone install. `policy.yaml` permits the configured model route and denies direct System
egress. The guest uses its loopback callback relay.

## Provider connections

**Settings → Providers** is the connection manager for subscriptions, API keys
and cloud credentials. Select **Add provider**, find the provider in the library,
choose **Just me** or **Entire instance**, and supply the fields for its connection
method. Only an installation administrator can create or manage instance-wide
providers. The library includes Claude, Codex, Cursor, OpenRouter, Tuara, OpenAI,
Anthropic, Amazon Bedrock, GCP Agent Platform, Azure AI Foundry and custom
OpenAI-compatible endpoints.

A library recipe defines its credential fields, refresh behavior, exact endpoints
and permitted binaries. Studio creates a connection-specific OpenShell profile
and provider through sandbox access. Provider names use
`system-provider-<connection UUID without hyphens>`; profile names use
`system-profile-<connection UUID without hyphens>`. Studio stores public
configuration and connection state, while OpenShell stores all credential and
refresh material. The browser cannot submit an arbitrary privileged profile.

A personal provider is attached only to threads started by its owner. An
instance-wide provider is available to the instance's threads and shared team
workspaces. For the same provider slot, a personal selection overrides the
instance selection in that member's thread; it does not replace the provider in
a shared team workspace. Selecting, replacing or disconnecting a provider
increments the environments' provider revision. The lifecycle owner reconciles
attachments through sandbox access, which rechecks the requested scope with
Studio. Disconnecting revokes the gateway provider and removes its selection.

Claude's subscription token stays in OpenShell. For Codex, the gateway owns the
access and refresh tokens; the guest's `auth.json` contains public account data
and an OpenShell reference rather than real tokens. Cursor similarly receives a
reference, while the gateway exchanges its API key for a short-lived access token.
GCP refresh material and AWS credentials also stay at the gateway, which performs
the configured token refresh or request signing. API-key providers receive the
same endpoint and binary restrictions.

The installation selects provider enforcement with
`SYSTEM_PROVIDER_EXECUTION_SCOPE=process|sandbox`; the connection form cannot
override it. Local Docker uses `process`, with exact executable paths. A Kata VM
uses `sandbox`: profiles carry `system.provider-execution-scope=sandbox` and the
single `/**` selector, since the mediator cannot attest guest executables. Its
owner and sandbox-access must both mount the same
[`provider-sandbox-policy.yaml`](provider-sandbox-policy.yaml) base, with no
filesystem, Landlock, process or independent provider egress clauses. The gateway
composes permitted endpoints from attached profiles.

Sandbox access independently pins `provider_execution_scope` in its operator
configuration. A profile or provider configuration from another execution scope
is rejected. Changing a backend requires draining/disconnecting old providers
and creating connections under the new scope; the system never broadens an
existing process-scoped provider automatically. Installation-owned providers,
including Vertex, must also use the backend's scope before they are attached.

Existing organization-scoped OpenRouter and Tuara records retain their original
scope during migration. Existing Claude connections remain personal. The owner
imports retained Codex handoff or private cache material into OpenShell, then
removes the migrated host files. A connection without recoverable credentials
shows **Reconnect**; migration never invents a credential or silently widens its
scope. Reconnecting an old record can explicitly choose personal or instance
access.

Provider selection manages credentials and attachment, not the compiled agent
model. The frozen native package still determines the runtime provider and model;
the default local package remains Vertex. Retained hosted admission and native
Vertex budget records remain separate authorization ledgers, described in
[model admission](../../../../docs/model-studio-admission.md) and
[native Vertex](../../../../docs/native-vertex-models.md).

## Exercise it

Connect a client to Chief's MCP endpoint with a fixture grant, then: create and
share a thread, `team.start` with instructions, and watch the owner journal record
created/ready/stopped. Both members read `team.get` while the sandbox is `Stopped`
(no wake, no model call). Answer a recorded question with `team.answer`; the owner
wakes the next generation and the same Adam session continues, then suspends.

Inspect without waking: `team.get`; `openshell sandbox get tm-…`; the owner's
`owner-journal.jsonl`; and read-only SQL on `team_delivery_environments`,
`team_delivery_bindings` and `team_delivery_suspensions` in the candidate schema.
Private Adam history lives in the sleeping sandbox; a transcript read returns
unavailable rather than waking it. The lifecycle contract itself is covered by
`team_work::minion_tests` (run with `TEST_DATABASE_URL`).

## Code checkpoints

A follow-up delivery can explicitly call `restore_code_checkpoint` with a retained
checkpoint ID after checking out its repositories. Studio reauthorizes every
`team.code_checkpoint.read` request against the source thread, the destination's
readers, the same project, and current repository access. Repository paths must
match the destination's recorded checkouts. The agent verifies each part and the
complete archive, refuses restoration while a coding session runs, and uses the
same pristine-clone/absent-app safeguards as boot-time restoration. Inspect each
repository's restore report: `kept_existing` means existing work was preserved,
not that the checkpoint replaced it. Restoration does not publish, merge, accept
guidance, or complete delivery; validate and publish through the normal tools.

A thread's code survives the loss of its sandbox. After every
`coding_session` call (at most once a minute while a session is still
writing, always once it settles) and before suspension, the minion captures
`/sandbox/repos/*` and `/sandbox/app`: per repository, a git bundle of every
local branch plus a snapshot commit of the working tree (tracked and untracked
files, honouring `.gitignore`), excluding what `origin/HEAD` already has. It
uploads the archive to System as `team.code_checkpoint` parts of at most 1 MiB
(16 MiB in all) and commits it; System verifies the digest, keeps the latest
three per thread (migration 0074) and stores the bytes in knowledge object
storage. Unchanged work is not uploaded again.

With each activation the owner reports where the files on the sandbox's disk come
from (`disk`): `{"origin":"copied","from":"<sandbox>"}` after a step up in size or a
move to Docker that copied `/sandbox`, `{"origin":"empty"}` for a new sandbox, or
`{"origin":"unknown"}` for one that started again after its volume was seen gone. The
continuation tells the agent exactly that: files kept (the same sandbox), files
copied, or files gone unless a checkpoint restored them. When Studio cannot know,
for example because an older owner reports nothing for another sandbox, the text says
so and tells the agent to look first (`team_work::recovery::Files`).

When a generation activates in a sandbox other than the one the latest
checkpoint came from, `activate` returns `codeCheckpoint`. The owner fetches each
part (`thread_code_checkpoint`), checks it, and uploads it to `boot/code/` before
`ready`, unless a move copied the files into this sandbox. The entry runs `system-agent code-restore` after cloning: it applies the
checkpoint only to a pristine clone or an absent `/sandbox/app`, so a restarted
sandbox, a repeated boot or work done since restore is never overwritten. Commits
pushed after the checkpoint win over it; the superseded working tree stays in
`refs/system/checkpoint`. The outcome is in `/sandbox/.coding/restore.json`, and
the replacement continuation tells the agent to read it. Uncommitted work done
after the last checkpoint, in-progress merges and the staged/unstaged split are
not recovered; nested repositories (submodules) are recorded only as their
commit. The eval is `apps/agent/evals/thread_code_recovery.rs`.

A continuation names the recovery it reports (`team_deliveries.recovery_generation`,
a foreign key to `team_delivery_recoveries`); no other delivery has one. Deliveries
inserted before migration 0117 carry none until Studio links them, which it does
automatically on every start (`team_work::link_continuations`); until then an unsent
one is not superseded or folded. Why the linking stays is in `apps/studio/AGENTS.md`
(Database).

A thread has at most one pending replacement continuation, besides one a
dispatch is already sending: that one keeps its row lock (`SKIP LOCKED`) and,
being earlier in the thread's order, is sent first. If the environment is lost
again before a continuation is sent, the unsent one is withdrawn
(`failure_code='superseded'`). The new one reports every recovery since the last
continuation that was sent or is being sent, across every notice superseded
since: a file loss or restore is never dropped, and the capture window is the
worst of them. `team.get`'s `recovery` (its window, checkpoint, `replaces`,
`filesLost`, `filesCopied` and `filesUnknown`) reports the same fold, and so does the thread's progress line unless
the work has failed or stays blocked. A
replacement locks the thread's `team_work` row before the supersede, as
`team.retry` does before it touches a delivery, so the only lock the supersede
skips is a dispatch's.
A person's `team.retry`, `team.answer`, `team.message` or composer message, Chief's
`team.message`, a member opening or pointing at a preview, and the delivery agent's
`team.source.list` and `team.source.checkout` each hold the organization's authorization
row, which every agent send also takes, so after taking it the request waits at most 5
seconds for any thread row.
`team.source.submit` lets the running generation submit its own thread's pushed head of an
Our Git repository for Source review, as the thread's owner with their `git_write`, through the
same callback relay; the sandbox never calls the Studio Source API itself.
`team.source.list` asks GitHub whether the thread's starter can push to each GitHub
repository it lists only after it releases those rows, so a slow GitHub never holds them.
When a dispatch holds the thread's environment or delivery longer (it holds both while it
sends), the request is refused as busy (503) with nothing kept, and the same call with the
same key can be made again; the preview's open page waits through it. A retry of failed
work restarts the sandbox only in a retry that is taken.

A dispatch that sends a continuation to a session that has failed blocks it
(`authority_or_session`), so failed work can end with continuations the agent never
received after its last delivered message. They describe the environment a new
session runs in, so `team.retry` on failed work does not withdraw them: retrying the
latest delivery starts a new session, seeded with the thread's earlier turns, and
sends every exhausted, authority-blocked or queued delivery to it as it is, in order.
Nothing is sent twice and no member message is withdrawn. When the latest delivery
was delivered, the retry sends a copy as a new delivery; a copied continuation names
the same recovery, so a later replacement supersedes the copy like any unsent one.

## Team workspace

Studio requests one Chief workspace for each ordinary project at startup and every
ten seconds for projects created since; the owner places it. Installation telemetry
has no automatic Studio project or Chief workspace. The privileged lifecycle action
`workspace_ensure {projectId}` requests an ordinary project workspace immediately.
Members talk to Chief with `conversations.create` and `conversations.message`;
Chief delegates delivery with `create_thread`. A workspace whose agent stops serving
is recorded `workspace_lost` and booted in place as its next generation; drafts
restore from checkpoints after replacement. A healthy workspace the owner restarts itself,
for a new agent, image or grant, is recorded `workspace_restarting` in its journal: its
files stay. Studio is told of both with the `workspace_lost` action, which ends the
generation.

When idle sleep is configured, Studio copies bounded transcripts before stopping
compute. A silent running turn protects its workspace for at most 30 minutes from
its recorded start. Completed turns and older stuck turns may sleep once the
configured quiet period has elapsed.

Connected-agent follow-ups request compute before checking fresh invocation
status. Scheduled memory work retries an expected startup wait every 15 seconds
with the same run, conversation and operation, retaining its evidence claim
without charging an attempt. The existing ten-minute run lease bounds this wait.

## Not covered here

The owner drives OpenShell through its CLI against one local gateway. This example does not qualify hosted
placement through the tenant `sandbox-access` service or its immutable guest
image. Those belong to the separate production-backend qualification. Recipient inbox acknowledgement
and crash-after-send recovery, external channels and Studio acceptance are unrun.
Minions journal no committed-runtime observations and have no observation spool:
they hold no broker authority, so Studio reads their committed inputs from the session.

The Discovery workspace and delivery sandbox images use the same `system-agent`
executable. Its prepared binding selects the corresponding isolated authored
role: `workspace` uses Discovery and `thread` uses Delivery. For offline
compilation or inspection, set `SYSTEM_AGENT_ROLE=delivery`; runtime selection
rejects a role that conflicts with the prepared binding. In Settings → Models, the
Discovery row sets the workspace's model and the Delivery row the thread's; each
falls back to the Default row.
