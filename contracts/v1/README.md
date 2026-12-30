# Retained branch-based Run contract, version 1

These schemas describe the existing branch/Run integration, not the native System/OpenShell lifecycle. Existing recorded operations and historical reads still use this API; fresh legacy Build requests are rejected. Preserve its signed bytes, branch refs, opaque IDs, and exact request identity while reconciling existing work. Native runtime ownership is documented in [the agent guide](../../apps/agent/README.md).

These JSON Schemas define the identities exchanged by Adam, Horde, Releases, and Signals. A Run owns one mutable Git branch. A checkpoint identifies an immutable commit on that branch; a preview identifies the exact commit and OCI image it serves. Feedback stays attached to its target commit even after the branch moves.

Use full branch refs such as `refs/heads/horde/<run_id>`, lowercase full Git object IDs, and OCI digests ending in `@sha256:<64 lowercase hex digits>`. Services must reject an unknown schema version instead of silently interpreting it as version 1.

The event envelope is delivery-at-least-once. Consumers deduplicate by `event_id`; producers preserve the same `event_id` and payload when retrying. `idempotency_key` identifies the originating operation and may appear in several distinct events. IDs are opaque strings, scoped by `tenant_id` and `project_id`; clients must not infer authority from their shape.

Run `cargo test --locked --test contracts` from the system repository to validate the schemas and representative valid and invalid messages.

Only the service that owns a fact can emit it. In this retained integration, Horde owns Run heads and validated checkpoints. Adam owns human feedback. The trusted builder owns the commit-to-image attestation and preview identity. Releases owns promotion and deployment records. Signals owns telemetry findings. A release must verify validation and build attestations before advancing `main`; these schemas alone do not authorize a release.

Before acceptance, Adam calls Horde's project-scoped `run_main_head` operation with `{"task":"<run_id>"}`. Horde reads the live source remote's configured base branch and returns its full ref and SHA as `expected_main_head`. Adam must not reuse the Run's original base SHA, which can become stale while the Run is open.

Horde's project-scoped `run_events` operation takes `task`, an optional nonnegative `after` cursor, and a `limit` of 1–1000. Every item in its returned `events` array satisfies the system event envelope. `next_cursor` is the stable SQLite sequence of the last delivered event; clients use it on the next request and deduplicate by `event_id`.

Signals may ask Adam to start a policy-approved Brief or Run with `PUT /adam/v1/action-intents/{intent_id}`. The body includes the source finding, Thread/Brief, exact tenant/project policy ID, objective, and registered repository. Adam verifies a dedicated per-project Signals token and its own policy before submitting to Horde. A replay of the same intent returns the same Run; changed content is a conflict. Release intents are not accepted by this route.

Horde signs the exact UTF-8 JSON bytes of a checkpoint payload with a dedicated 32-byte key: `HMAC-SHA256(key, "horde-run-checkpoint-v1\\0" || payload_bytes)`. The attestation transports those bytes as base64 and the signature as lowercase hex. Releases verifies the signature before parsing the payload and does not reserialize it for verification. Test vector: key `0x42` repeated 32 times, payload bytes `{"run_id":"run-1"}`, signature `e15cecc20555668b8f23e261159e379e8a9c34b144e425826e528a1a77eda5c5`. The vector only tests the signing algorithm; a real checkpoint must satisfy the full payload schema.

Adam separately signs an accepted preview and checkpoint with `HMAC-SHA256(key, "adam-run-acceptance-v1\\0" || payload_bytes)`. Releases compares all signed identities and the preview's stored digest before changing Git. Keep the Horde and Adam keys separate, and do not give Releases a route that signs either proof.

Releases stores the full immutable image reference (`<registry>/<image>@sha256:<digest>`) in preview and release records. Release idempotency is scoped by tenant and project. A retry first reads `GET /v1/releases/{idempotency_key}?tenant_id=<tenant>&project_id=<project>` and verifies the returned Run and accepted checkpoint identity before interpreting the state.


## Module HTTP errors

`http-error.schema.json` defines the shared failure body:

```json
{"schema_version":1,"error":{"code":"outcome_unknown","message":"Operation outcome is unknown; reconcile its identity.","retryable":false}}
```

HTTP status retains its meaning: 401 for missing or invalid credentials, 403
for denied scope, 409 for conflicting operation identity, and 503 for a known
unavailable dependency. Error codes are stable lowercase identifiers; messages
are bounded safe explanations, not upstream diagnostics. Successful payloads
retain their owning endpoint's versioned schema. Existing services migrate
explicitly; this schema does not claim all deployed endpoints already conform.

`retryable` describes transport retry guidance, not permission to repeat a
mutation with a new identity. A mutation interrupted after dispatch may have
committed. Return `outcome_unknown` with `retryable=false`; reconcile the same
durable operation ID before proceeding. Idempotent resubmission is safe only
where the owning API has verified replay semantics. Request IDs correlate HTTP
attempts and do not replace durable idempotency keys. Producers must retain
credentials, source diagnostics, and private user data outside error bodies.

## Branch-first artifact promotion

A branch-first checkpoint signs `tree_sha`, `expected_main_head`, the full
`artifact_digest`, and `build_id` alongside the original built `commit_sha`.
Integrate current main into the Run branch before validating that checkpoint.
Release creates a merge commit whose tree must equal the signed tree, and
records `merge_commit_sha` separately from the original built commit. The
artifact and its provenance remain unchanged.

The source must atomically compare both the expected main head and accepted Run
head while advancing main. Smart HTTP supports this through an atomic receive-pack
transaction containing the main update and an unchanged Run-ref assertion.
Unsupported sources hold branch-first promotion rather than weakening this check.
A successful merge does not authorize a rebuild during deployment.

## GitHub synchronization

Releases owns `GET /v1/sync?tenant_id=<tenant>&project_id=<project>`, whose
response satisfies `sync-status.schema.json`. Authorization must establish
the requested tenant/project before reading observations or publication jobs.
The existing scoped Releases client token authenticates these routes. The
response identifies schema version 1, tenant, project, and connection enablement.

Each observation binds a GitHub branch or pull-request source ref to its exact
commit SHA and retained WALGIT ref under
`refs/heads/imports/github/<source-ref-sha256>/<commit-sha>`. A false
`present` records a removed or rewritten source observation while retaining its
Git objects. Horde consumes the current base-head ref under
`refs/heads/upstreams/github/base/<base-branch>` before validating checkpoints.
Only Releases synchronization may write these imported namespaces.

Publication records identify the release's merge commit, the branch completion
flag, the tag completion flag kept for compatibility (true only on publications
from before publication stopped creating tags, false from now on), attempt
count, and a safe bounded reason. Their states
are `pending`, `published`, `retryable_failure`, and `held`; deployment state
remains in the existing release record. The 64-character release ID derives
from the tenant, project, and durable release idempotency identity, so clients
must use the returned ID rather than constructing one.

`POST /v1/sync/<release_id>/retry?tenant_id=<tenant>&project_id=<project>` has
an empty body and returns 202 with the same status schema after scheduling the
existing scoped job. The
worker inspects remote refs before retrying a publication. This operation never
builds an artifact, starts a Run, or authorizes deployment.

## Thread holds and release check results

A member places a hold from the thread it affects, so the people on that thread see
who holds what and why. These shapes are the interfaces between Studio, Releases and
the release controllers (`studio-release-holds`, `releases-release-holds` and
`releases-check-results` in [`../interfaces.json`](../interfaces.json)). Each is at
level 1. Today only Foundry's release controller and its followers act on holds; see
[Limits today](#limits-today).

- **The hold record** (`release-hold.schema.json`). Studio owns it. A hold names one
  target that the thread's project owns: a `track` (promotion into it waits; for
  `developer-preview`, no new build is published to it), a `release` (that build goes
  no further) or a `rollout` (installs that follow a track on one deployment target, or
  one `install`, keep what they run). It carries the holder, the reason, the thread,
  its `cause` and `expires_at`.
- **The controller read** (`release-holds-read.schema.json`). Studio serves the
  project's holds in force at `GET /internal/managed-releases/{tenant}/{project}/holds`.
  It authenticates the caller with the managed Releases credential of that project,
  as for `execution`, so only the Studio that owns the project's Releases scope can
  hold its tracks. Releases relays the same body unchanged to controllers and
  followers at `GET /v1/managed/{tenant}/{project}/holds`. A controller takes holds
  only from this read, never from a request body or a file on a host. A lifted,
  resolved or expired hold is absent from the read. Only Releases' own service token
  reads the relay, for any project the source broker routes to its Studio. When that
  Studio cannot be read, Releases answers 502. While the relay is switched off it
  answers 404, which a controller also counts as a failed read.
- **When a hold counts.** The controller reads the holds of each repository it is set
  up for at the start of every promotion pass, so a hold counts from the next pass and
  ends at its own `expires_at` at the latest. It stops the next step only: what is
  already published or running stays, and builds go on.
- **A failed read.** The controller reads each repository's holds separately and keeps
  the last good read of each. The holds it knows stay in force until each one's own
  `expires_at`, and other promotion goes on while that read is less than 4 hours old.
  Once it is older, or when there never was one, a release that changes a component of
  that repository waits. Other releases go on, and so does an earlier checked release
  without such a change. If the controller cannot tell which components the repository
  has, all promotion waits.
- **A held build that cannot be looked up.** While Releases cannot say what a held
  build is, all promotion waits, and so do the controller's updates of itself and of
  Releases.
- **Who is told.** One email says that promotion waits: as soon as it waits for a failed
  read, or after 5 minutes for a held build that cannot be looked up. Another goes out
  when more comes to wait than the last one said, and one when the read or the lookup
  works again. A person on the host can let promotion go on without the holds that
  cannot be read or looked up, for at most 24 hours.
- **The install control document.** Two updaters read an install's hosted control
  document. The Python Standalone updater (`standalone/control.py` in oss-sre) accepts an
  optional `holds` array of these records in it and pauses while a `rollout` hold for
  that install is in force. The Rust host updater
  (`packages/system/src/host_update/engine.rs`) refuses the whole document when it carries
  `holds`, even an empty array, so that install follows no update, pause or maintenance
  until the field is gone. The document's writer does not fill `holds` today and must not
  until the Rust updater accepts it. Standing release policy, such as
  general-release-only hosts, is not a hold and keeps its own settings.
- **The release check result** (`release-check-result.schema.json`). One record per
  build and deployment target, kept on the Releases build and returned with the build
  read as its `check_results` array. A second run on the same build and target updates the record and raises
  `runs`. It never adds a second verdict. A build that no check reported on has no
  `check_results`, and reads as it did before.
- **The release check report** (`release-check-report.schema.json`). A release check
  sends it once when a run starts (`running`) and once when it ends (`passed`, `failed`
  or `held`, the last two with the `step`):
  `PUT /v1/managed/{tenant}/{project}/builds/{build_id}/check-results/{deployment_target}`
  on Releases, with `Authorization: Bearer` and the managed credential of that scope,
  as a controller's other calls. Releases answers 200 with the record. `run_id` names
  the run: the same `run_id` again updates that run and counts once, so a report can be
  sent again after an uncertain answer; a `run_id` not seen before on the same build and
  target is a rerun and raises `runs`. A late report never undoes a newer one: `running`
  does not replace its own run's verdict, and a report of a run the record has moved
  past changes nothing. Each answers 200 with the record as it stands. A body that is not level 1 answers 400, a build the
  scope does not have 404, and neither changes a record. The record is a fact about
  the build: it holds, publishes and promotes nothing by itself.
- **What Studio does with it.** The Studio that owns the project reads the build as it
  already does for published and deployed, and adds "checked: passed, failed or held",
  with the step, to every thread whose merged change is in that build. A later run on
  the same build shows there as a rerun of that check. `running` is not told. Studio
  speaks level 1 and reads only `deployment_target`, `status`, `step` and `runs`; a
  Releases that returns no `check_results` tells nothing, so Studio and Releases can be
  released in either order.

### When a hold ends

A hold ends when its `cause` resolves: the thread closes (`thread`), or that check
passes on that build and deployment target (`check`). The thread's owner or a project
admin can lift it at once, and its holder can renew it with a reason. `expires_at` is
only a backstop for a hold nobody remembers. Studio bounds it with named settings:
`STUDIO_THREAD_HOLD_DEFAULT_HOURS` (default 4 hours) and `STUDIO_THREAD_HOLD_MAX_HOURS`
(default 24 hours).

A member places, renews and lifts holds on the thread over the System MCP
(`threads/<threadId>/holds`). Placing one needs `execute` on the thread, so a guest or
someone outside the project cannot, and the Releases scope comes from the thread's
project, never from the request.

### Limits today

- Holds work on Foundry only. A `rollout` hold keeps an installed Hamster on what it runs
  only when that install shares its host with the release controller, as Foundry does: its
  Python updater also reads the controller's last good read. Such a hold is for
  `standalone-linux-x86_64` and names no install. It can take about two minutes to act. No
  other install follows one yet, neither a customer's own nor a hosted one. Sending holds to
  those has to wait until the Rust host updater accepts `holds` in the control document.
- A hold placed through a repository that the controller is not set up for stops
  nothing.
- A hold placed while its repository cannot be read is not seen until the read works
  again. Neither is a lift or a renewal: the hold counts as last read, until the
  `expires_at` it had then.
- A signed release holds every component, so a later release that also contains the
  waiting change waits too.
- A component that no release project's settings name, such as `postgres` or
  `sandbox-images`, belongs to no repository here, so it does not wait for a failed
  read. It does wait when all promotion waits.

### Cutover from file-made holds

When a controller starts to read Hamster holds, it imports each hold made by editing
a file as a Hamster hold on the thread, with the file's reason and a fresh expiry, or
reports it and leaves it in force until its holder moves it. It drops nothing
silently.
