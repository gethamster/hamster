# Runtime authorization

Zitadel is the identity authority. System owns resource grants. OpenShell enforces
sandbox transport, workspace membership and execution policy. Local, self-hosted
and hosted installations use the same verification and grant code; their issuer,
endpoints, trust roots and registered principals are installation configuration.

## Principals and credentials

A principal is the exact `(issuer, subject)` pair verified from a token. Email,
login name, tenant ID, session ID and sandbox generation are not principal IDs.
An OAuth client ID is a credential identifier and may differ from its subject.

| Actor | Lifetime | Authority |
| --- | --- | --- |
| Person | Existing Zitadel account | Explicit System organization and resource grants |
| Chief (Discovery role) | Project workspace | Current workspace grant and execution generation; knowledge writes need the asking person's own grants |
| Delivery agent | Work thread | Current work grant and execution generation |
| Runtime service | Installation | Assigned runtime callbacks and workspace operations |
| Sandbox owner | Installation | Lifecycle operations and issuance for live bindings |
| Policy service | Installation | Constrained workspace policy updates after System authorization |
| Model broker | Platform service, shared by the hosted instances it serves | Not a principal: it presents one instance's broker authority credential and acts on behalf of no person. It can claim a call permit, renew the call's lease, and report the call's receipt and telemetry; the connection enrollment route accepts the same authority credential. It holds the platform's provider identity and each instance's authority credential. It can never act as a member. Studio's broker routes give it only permit, lease and connection fields, plus the credential of the provider connection the permit names, of any scope, for the call it claims, never organization content; the model requests it relays are those the agent sends it ([model broker contract](model-broker-contract.md)) |

System reserves an agent principal before creating it in Zitadel. Retries resolve
the same reservation. A missing or disabled established principal fails closed;
it is not silently recreated. A new sandbox generation retains the agent's
principal and receives new execution authority.

A Zitadel `tenant_admin` grant authorizes both organization administration and
content operations, including agent execution, within that tenant. System
projects it into its existing organization-administrator and content-steward
permissions automatically; administrators do not need a separate content grant.
The `tenant_member` grant projects to Editor and Executor at the organization
root, matching self-hosted invited contributors: read, comment, edit, create and
execute. It does not grant approval, release, Git merge, access management,
organization management or delegation. Removing the identity grant removes its
projected permissions; downgrading it retains only the new role's permissions.
Local suspensions and independently authored grants and denies remain authoritative.
A member missing `approve` or `git_merge` on a project can also ask for it in a
teammate message: `teammates?grantors=<action>` names who can grant it, and the
grantor's assistant offers only the role System resolves for that project, saving
the grant after the grantor confirms. Settings > Access remains the other route.

Internal access tokens support RSA signatures with keys of at least 3072 bits
and P-384 signatures. Tokens carry an explicit issuer and audience, `iat`, `exp` and `jti`,
and a maximum lifetime of five minutes. Receivers verify signature and claims
before using the principal. System also checks active token
status with Zitadel and current database grants. A live-binding token is recorded
against its exact agent, binding and generation; the same stable principal cannot
use a token from an old generation against a new one.

The provisioning signing credential and renewable service credentials stay in
private host files. They never enter an agent workspace, tool arguments or guest
environment. Service clients reread renewal credentials when obtaining a new
token. Tokens and secrets are omitted from logs and ordinary debug output.

Session context uses a separate, one-minute P-384 (ES384) proof with type
`system-session+jwt`. Its issuer and subject identify the actual signer; its
audience selects the receiving service. Organization, conversation, acting
member and delegation are signed context, not replacement principal IDs.
Session ownership includes those scope fields as well as the principal, so one
System service cannot accidentally merge different members' conversations.

System-to-agent and agent-to-System proofs use different keys. The derivation
root stays with System. A runtime receives only its callback signing key and
System's public verification key. A sandbox receives the equivalent keys for
its execution generation. It cannot sign a System-to-agent proof or acquire
another generation's callback key.

## Discovery, delivery and knowledge

Discovery and Delivery agents work in OpenShell sandboxes. System remains the
owner of project state, work ordering, accepted results and knowledge. A handoff
creates or updates durable work in System, with the initiating actor and resource
IDs. It does not transfer Discovery's credential to Delivery.

```mermaid
sequenceDiagram
    participant D as Discovery sandbox
    participant G as OpenShell gateway
    participant H as Trusted sandbox owner
    participant S as System
    participant L as Delivery sandbox
    D->>G: Scoped callback through the service forward
    G->>H: Callback on the authenticated forward
    H->>S: Agent token + live binding + operation
    S->>S: Verify principal, generation and resource grant
    S->>S: Record work and assign Delivery principal
    H->>G: Start or wake the assigned execution
    G->>L: Deliver assigned work
    L->>G: Result callback
    G->>H: Callback on the authenticated forward
    H->>S: Delivery token + live binding + result
    S->>S: Validate and persist result under the actor
```

The guest talks to its loopback relay. The owner polls that relay through an
OpenShell service forward, attaches the token for the recorded live agent and
forwards only an allowlisted System callback. Guest input cannot select the
System origin, acquire host credentials or call the token-issuance endpoint.
System returns results through the same bounded path. Delivery validates with
`validation_run`: the runtime in the thread environment executes the
command and records its argv, exit code, git revisions, toolchain and output tail
through `team.validation`; a missing toolchain is recorded without running.
The runtime drains both command and version output with fixed resident capture.
The output tail contains at most 4,000 characters and 8,000 UTF-8 bytes.
Invalid UTF-8 and NUL become U+FFFD. Diagnostics use each pipe independently,
with stdout precedence, and remain available after the tail evicts early output.
Missing-toolchain names stop at 256 characters, with an ellipsis for truncation.
Timeout, read failure, or cancellation attempts to terminate the original process
group and the exact child. Normal capture drains both pipes before it reaps the
direct child. Before cleanup can reap that child, the runtime discards authority
for further group signals. This order prevents signals to a reused process ID.

Timeout and read failure allow one additional second to reap the child.
If cleanup fails, the error retains the original cause and signal outcomes.

Cancellation and incomplete cleanup use best-effort termination and child reaping
on drop. These attempts do not guarantee termination of descendants that leave
the original group. Normal completion requires child exit and both pipe EOFs
within the command deadline.
Dependency preparation is requested only by the trusted installation service,
using current project source authority. Coding threads may restore matching
successful artifacts through their lifecycle owner; they cannot publish shared
cache entries. Project members can read preparation status, and project approval
authority controls manual retries.
`preview_open` (`team.preview`) records one app port that answers HTTP on the
sandbox loopback, with the command that starts it, for the current generation
(at most 4). Only a member with `execute` on both the project and the thread opens it, at
`/sandbox-previews/open/{thread}/{port}` on the preview runtime; a reader sees the
preview without a link. The runtime resolves the thread through
`POST /internal/sandbox/preview/resolve`, which also asks to wake a suspended
sandbox, then authorizes the `tm-` sandbox with that `port`. A request with a port
admits only a port the current generation declared, and records the use. The
thread's starter keeps the checks from before thread previews: their private
conversation, the project and the thread, each for the requested action. Another
member who can run the thread, and a starter whose conversation does not admit the
action, get only the preview runtime's port request and, from sandbox access (which
sends the method, and for `ForwardTcp` the port it opens), `GetSandbox` and a
`ForwardTcp` to a declared port, each checked as `execute` on the project and on
the thread; exec, SSH, `UpdateConfig`, start, stop, `create` and `delete` stay with
the starter's own checks. Without the method or the port, that member is refused.
Studio records each `team.suspend` and never answers it as held; the runtime asks
once. While a preview was used in the last 2 minutes (an open tab renews its lease
every 20 seconds, so this holds while a tab has it open), the recorded suspension is
deferred, for at most 60 minutes from the ask, and Studio's idle pass requests it
once the preview is idle or the 60 minutes pass. Delivering a message to the thread
withdraws a deferred suspension, so that turn asks again and the next idle period
starts its own deferral. An ask while Studio is updating the thread's environment,
such as sending it a message, is refused rather than waited on. A generation a
member's preview woke has no message to run, so Studio asks for it when it becomes
ready, deferred the same way. A thread whose runtime never asks is suspended by
Studio once it is parked: 3 minutes after its work last changed while it waits for a
person's answer, and 2 minutes after its work ended (completed, failed, blocked, or a
session ready for a message), with no message queued, and as long after its last
message, completion, preview use and change of checkpointed code. A thread still
running waits 70 minutes after its last message, completion and preview use, or 60
minutes into a preview's hold, and in either case only 70 minutes after its
generation's last change of checkpointed code or end of a coding turn, whichever is
later. A running coding session takes a checkpoint about once a
minute, but a re-commit of unchanged code is not a change. Coding progress holds it
too, and each Cursor report counts as progress, so a live Cursor session keeps its
thread's slot until it exits, a member stops the thread, or the thread is archived.
A runtime
that saved no draft names no draft checkpoint,
and Studio records the one this generation observed, else the one the thread last
stopped with, refusing when there is neither. Every declaration names
the command that starts the app, so a sleeping thread's latest previews keep their
link, which wakes it. Its
owner restarts those apps, the agent declares them again without a model turn, and
that declaration ends the earlier previews. Outside a turn the runtime may call
only `team.preview`, `team.suspend`, `team.code_checkpoint` and
`team.source.authorize_remote`. A suspension ends the conversation's harness
session, so every activation names the runtime's session by its binding, and
Studio admits those four on the current generation's binding key alone (a turn's
calls of them pass the same way). Every other capability still needs the
conversation's current session. Only an open or an authorize with a port
is preview use and defers a suspension; completion is not, so a delivered preview
nobody opened never reads as held. A
completed thread stays suspended rather than retired while all of these hold: a
preview was used (or the thread completed) in the last 14 days, a rolling window
that each open and each authorize with a port renews; some generation declared a
port; its sandbox is not known to be gone; and the starter's grant is
unrevoked and unexpired, with a token, on an active account. Its link in Studio and
in an assistant's `read threads/<id>` then wakes it like any sleeping thread's, with
no model turn, but only while the starter can still execute the thread; a completed
thread never restarts in another sandbox. When any condition fails, the lifecycle
owner retires it and deletes its sandbox; its previews are then not found. A pending
wake keeps the sandbox, however long it waits: it ends only once the thread is lost, or
its owner offered another sandbox because the recorded one is gone. A failed
thread's previews open under the same conditions, but its sandbox is not retired
when they lapse, so `team.retry` can run it again.
Where the tenant sets a thread sandbox budget (`STUDIO_THREAD_SANDBOX_CONCURRENCY`
running, `STUDIO_THREAD_SANDBOX_LIMIT` kept, the numbers its sandbox quota enforces),
Studio asks the owner for no start beyond it: a new thread or a wake waits queued,
as an unfinished thread's status says, until a slot frees, earliest first. A queued wake is
still pending, so a completed thread keeps its sandbox while it waits, as above.
A new thread that waits only for a kept slot first retires the suspended
completed thread whose retention runs from longest ago (`retire_reason`
`capacity`), ending its retention early; unfinished, failed, running or waking
threads are never retired for room.
The quota has room for one project workspace beside those threads. Each project has
its own workspace, the size of a thread sandbox, so every workspace after the first
takes one running slot, and one kept slot while it keeps a sandbox, from the threads.
Under a budget a workspace with no Chief traffic for 30 minutes sleeps and gives its
running slot back, except the one used most recently
(`STUDIO_WORKSPACE_IDLE_SECONDS` sets the period for every workspace; `0` keeps
workspaces always on).
Studio also asks the lifecycle owner to stop, keeping its disk, any thread that is
not stopped and that its runtime left running (`idle_one`): once 70 minutes have
passed since its last completion, preview use, delivery and activation, or once a
hold reaches 60 minutes, which Studio starts itself for such a thread in use without
one; never within 70 minutes of its generation's last code change or end of a coding
turn, and never while its coding may still be writing. It names the draft checkpoint
the thread holds and never invents one: a thread with none is stopped without one, and the stop revokes
its binding as an idle-disk suspension.
A member's `team.retry` of failed work asks for the same stop at once when the
thread's environment is active, unless its coding may still be writing
(`restart_for_retry`): the retried delivery waits until the sandbox has stopped, then
wakes the same sandbox with its disk under the next generation and a new agent
process, so state the failed process held does not fail the new session too. The
retry needs no permission beyond `execute` on the thread, and only a retry asks.
Studio serves no preview traffic.
Delivery has no walkthrough step: it takes no screenshots of its own, and Studio
no longer has a `team.screenshot` operation, so an agent of an earlier
release loses its `thread_screenshot` and `walkthrough_base` tools. When the
request asks for screenshots, the coding session captures them and lists them in
its report, and `delivery_run` sends each with `team.delivery_screenshot`, which
no agent tool offers, to the thread before completion, for every repository, with
or without a pull request. Studio cannot tell `delivery_run` from the delivery
agent's model on this operation: that the model takes no screenshots rests on the
agent offering it no tool for it. A screenshot that is not attached is named with its
file and the reason in the completion summary. Each is a PNG of at most 1 MiB at
an index from 0 to 7, with a one-line plain-text caption and an optional before or
after side. An item sent again at the same index replaces it. Studio stores it in
object storage
and serves it at `/api/v1/threads/{id}/screenshots/{screenshot}` only to members
who can read the thread, as `image/png` with `nosniff` and `no-store`. A
successful Delivery calls `team_complete` with its result and the
operation IDs of passing runs on the current revision. System refuses unrecorded,
failed or missing-toolchain runs and runs on uncommitted changes, and publishes
an attributed OKF result and records completion in one transaction, preserving
the thread's visibility, accepted scope revision, principal and generation.
Identical retries return the same publication. No separate Discovery prompt is
needed to put the result in team knowledge. Human acceptance and release remain
separate operations; the result records Delivery's summary and the recorded
validation runs, not independent approval. A sandbox filesystem is not the team's knowledge store.
After the completion commits, Studio adds the newest generation's walkthrough to the
pull request the summary names, as the GitHub App with a token narrowed to that
project repository's contents and pull requests: a parentless commit of the PNGs
under `refs/system/screenshots/<thread>` (outside branches and tags) and one marked
Walkthrough section in the description, linking them by commit under their escaped
captions. It does so only
for a pull request from the thread's own `system/<first 8 characters of the thread id>-…`
branch (or one naming the full thread id) in that
repository, and a failure never touches the completion. GitHub's attachment upload
accepts no third-party App token, so the thread itself never uploads them.

Private memory is scoped to one person in one organization and is served only when
the verified audience is that person alone (`audience == [actor]`) or the
conversation is verified as that person's own private, project-bound Chief
session or memory-dreaming session. Thread work and other isolated conversations
do not qualify as own sessions. Private memory is never mounted into a sandbox.
Delivery has no memory capabilities. See the
[private memory runbook](private-memory.md) and
[ADR 0011](adr/0011-private-memory-and-dreaming.md).

Project vocabulary (ADR 0012) learns from a person's own human-typed messages in
project threads and in their own Chief sessions, from code Studio fetched itself, and
from names delivery reports. Private messages are read only by a vocabulary run in
their author's own isolated, confined conversation, and leave it only as names and a
short definition cited by opaque reference; a new name only private messages use waits
until shared material uses it. Learned changes are accepted by the `System vocabulary`
principal and only for `type: term` files; terms never carry rules, which keep human
acceptance. Undo, Not a term and Correct need knowledge edit permission on the project;
pausing learning needs approve. See the [vocabulary runbook](product-vocabulary.md).

## Hosted issuer federation

Hosted tenants retain their separate Zitadel instances. The System OpenShell
build reads the private sandbox-access federation registry. Local development
uses the same registry schema, served by its loopback System installation.

The federation contract admits only operator-registered issuers, audiences
and principals. A token's unverified issuer can select an existing registration;
it cannot cause discovery or network access to an arbitrary URL. The gateway's
workspace key includes both issuer and subject, so identical subjects from
different installations cannot collide. Membership changes retain the original
principal pair in System and use its deterministic gateway representation.

Only the configured policy service can receive workspace administration, and
that service still requires the caller's live System grant and the operator's
network ceiling before changing policy. No federated tenant receives a global
administrator role. Missing registrations, stale authorization or unavailable
verification fail closed.

## Verification and cutover

The candidate has been exercised against two independent local Zitadel instances
and the federated OpenShell gateway. Equal subject names received separate workspace
identities: each issuer could read its own workspace and was denied the other.
Service authentication, Ed25519 verification, agent subject preservation and
rejection of forged signatures also passed. A live revocation probe
confirmed that disabling the principal makes its token inactive.

The current Ed25519 sandbox image passed callback admission, knowledge publication
and readback, denial of owner-only endpoints, and rejection of proofs signed for
another principal, direction or generation. Disabling its Zitadel principal
rejected the next callback; reactivating that same principal restored access.
System-signed Eve sessions accepted the original scope and rejected another
actor or conversation. These checks used disposable local identities and no
model inference.

A separate Delivery sandbox read that knowledge and persisted a progress result
through the same gateway path. System denied direct knowledge publication from
Delivery and rejected a Discovery-signed proof on the Delivery binding.

Hosted candidate publication records a version-2 principal receipt in its own
namespace, using conditional creation and verified readback. It does not exchange
the retired shared federation token. Dedicated Zitadel installations disable the
old sign-in bridge even when its environment variables remain present.

The qualified gateway is [System OpenShell 0.1.6-system.1](https://github.com/gethamster/oss-openshell/releases/tag/v0.1.6-system.1).
Its macOS release binaries also passed the live checks above. Deployment requires
the corresponding installation configuration and verification of that deployed revision. Existing
running sandbox generations must finish or be explicitly drained before changing
their session protocol; merging source alone does not upgrade them.

For an existing hosted installation, apply the change in this order:

1. Retain each tenant's exact issuer and established subjects. Provision distinct
   installation service and policy identities in Zitadel, and materialize their
   private client files for sandbox-access. Keep the operator mTLS identity for
   gateway bootstrap; it is not a tenant identity.
2. Record the current workspace bindings and complete or drain active execution
   generations. Preserve gateway storage, tenant databases and project files.
3. Install the qualified gateway and sandbox-access together. Configure the
   gateway's private `/v1/federation/issuers` registry URL and the access service's
   `service_identity_file` and `policy_identity_file`. An unavailable registry
   must deny tenant authentication throughout this transition.
4. Deploy the matching System, runtime and tenant-manager revisions. Re-enroll
   existing workspaces with their canonical runtime and owner principals. Read
   back the exact membership and version-2 principal receipt before routing work.
5. Exercise Discovery-to-Delivery work assignment, result persistence and
   knowledge readback through the gateway. Verify cross-tenant denial, old
   generation denial and live principal revocation on the deployed revision.

Do not replace an issuer, recreate a tenant or accept the retired shared token
to conceal an enrollment conflict. Reconcile the recorded operation and its
established identity before resuming work.
