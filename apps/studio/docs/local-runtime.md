# Local runtime

Foundry and Local run as isolated candidates alongside the existing system installations. Foundry serves the React build and API from a native Rust process, while each candidate has separate PostgreSQL, Adam, Horde, Releases, and Signals state. The candidate containers reuse the existing installation's private networks, build daemon, deployment daemon, registry admission, Git proxy, and caches.

This runbook describes the local candidates assembled on October 2, 2026. It does not authorize a production cutover. Keep the original `17300..17308` and `17400..17408` endpoints available until the replacement passes the installation's readiness gates.

## Addresses and dependencies

| Service | Foundry candidate | Local candidate |
| --- | --- | --- |
| Workspace, API, and documents | `http://localhost:17310` | `http://localhost:17410` |
| Headless Adam | loopback `17311` | loopback `17411` |
| Horde bridge | loopback `17312` | loopback `17412` |
| PostgreSQL | loopback `17313` | loopback `17413` |
| Releases | loopback `17314` | loopback `17414` |
| Signals | loopback `17315` | loopback `17415` |
| Candidate deployment / preview | `17360` / `17370` | Hello `17460` / `17470`; Calculator `17461` / `17471`; Notes `17462` / `17472` |

The browser origin includes its hostname and port. Session cookie names, CSRF, document connection grants, and authentication callbacks must use the same canonical origin. A request to `127.0.0.1` is not interchangeable with a browser request to `localhost`.

Horde has no public candidate port; the bridge accesses its candidate data and coordination socket. Releases reaches `deploy-docker:2375` on the existing deployment network. Its candidate project names and ports differ from the original deployments. Signals currently uses the existing installation's ClickHouse service with a separate candidate Signals database and scoped credentials. Foundry verifies server-configured backend project, organization, and tenant associations before dispatch.

## Private configuration and state

The assembled runtime uses `$HOME/.local/share/hamster-foundry/{foundry,local}` for trusted private configuration and logs. Each directory contains `backend.env`, `postgres.env`, `adam.env`, `horde.env`, `bridge.env`, `releases.env`, `signals.env`, and `release.json`. Shared access metadata lives under `$HOME/.local/share/hamster-foundry/shared`. Existing Git and registry configuration remains under `$HOME/.local/share/hamster-system/{foundry,local}/config`.

Create private directories with mode `700` and credential files with mode `600`. Do not copy these directories into the repository, include them in build contexts, print environment values, or attach model transcripts to a PR. Keep immutable candidate image references in a private `candidate.env`; the checked-in [template](../../../distribution/studio/candidate.env.example) contains no image lock or credential.

Each candidate uses these Docker volumes:

| Volume suffix under `hamster-foundry-workspace-<candidate>-` | Contents |
| --- | --- |
| `postgres-data` | Foundry product database and migrations |
| `adam-data` | Agent sessions and conversation history |
| `horde-data` | Horde SQLite database and coordination state |
| `workspaces` | Candidate execution checkouts |
| `releases-data` | Preview, acceptance, and release records |
| `signals-data` | Candidate findings and resolutions |

Both Adam candidates also mount `hamster-foundry-workspace-adam-access` read-only at `/run/foundry`. This volume holds an access-only model credential, not a refresh credential.

The [candidate Compose file](..//private/path/system-resources/studio-candidate.compose.json) declares these data volumes and the existing system networks as external. Startup fails when a dependency is missing rather than silently initializing replacement state. For a fresh candidate, create its empty product volumes explicitly; provision Horde through its normal workflow or restore a quiesced, SQLite-backup-API snapshot and matching workspaces. Do not copy a live SQLite file or activate two credential refresh owners. Existing candidate volumes are already populated and must survive restarts.

## Configure service boundaries

Copy [the backend template](../deploy/backend.env.example) into the private runtime directory. The template deliberately cannot start until the operator configures credentials.

| Setting | Required relationship |
| --- | --- |
| `DATABASE_URL` | Candidate PostgreSQL database and credentials from `postgres.env` |
| `FOUNDRY_BIND`, `FOUNDRY_PUBLIC_ORIGIN`, `FOUNDRY_WEB_DIR` | Loopback listener, exact browser origin, and absolute `web/dist` path |
| `FOUNDRY_ADAM_SERVICE_SECRET`, `FOUNDRY_ADAM_SERVICE_AUDIENCE` | Match Adam's `ADAM_FOUNDRY_SERVICE_SECRET` and `ADAM_FOUNDRY_SERVICE_AUDIENCE` |
| `FOUNDRY_BACKEND_CREDENTIALS_JSON` | Server-owned backend project map with organization, tenant, scoped service tokens, and trusted repository |
| `FOUNDRY_ACCEPTANCE_KEY` | Base64-encoded 32-byte key matching `RELEASES_FOUNDRY_ACCEPTANCE_KEY` |
| `FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN` | Optional private service credential, at least 32 bytes, matching the operator-owned Horde maintenance policy; see [upstream maintenance](../../../docs/upstream-maintenance.md) |
| `RELEASES_FOUNDRY_PROJECTS_JSON` | Exact migrated tenant/project pairs that require Foundry v2 acceptance |
| Signals' `RELEASES_RESOLUTION_PROJECTS_JSON` | Exact tenant/project pairs, private Releases URL, and matching coordinator token used to verify repair resolutions |
| Horde Run attestation key | Match Releases' configured Horde attestation verifier |
| Adam Foundry grants | Allow only the intended project/organization scope and Foundry tools adapter |
| `ADAM_FOUNDRY_TOOLS_URL` | Reach the native Foundry process from the candidate container, currently `http://host.docker.internal:17310` or `:17410` |

Keep backend project credentials on the server. A browser-selected project does not establish its organization/tenant association. Adam's model tool calls must use their scoped Foundry conversation grants; user cookies never become service credentials.

## Start or restart the candidates

Build Studio once after source changes:

```sh
./scripts/check.sh
cargo build --manifest-path server/Cargo.toml --locked
```

`scripts/check.sh` checks Rust formatting, types, unit tests, and builds and tests the frontend. The native binary serves `web/dist`; running Vite separately does not qualify the assembled origin.

For each installation, copy `../../distribution/studio/candidate.env.example` outside the repository and set the correct private paths, port numbers, existing network/cache names, and qualified immutable image references. Local uses the `174xx` ports and `hamster-local_*` networks/caches. Use `sha256:<image-id>` for an already built local image or a registry reference ending in `@sha256:<digest>`; floating tags cannot pass the validator. Build backend component images in their owning repositories using their established build/release workflows before updating that private lock.

Export the installed distribution resources once with `system resources export /private/path/system-resources`. Validate without changing containers or printing resolved secrets:

```sh
bash ../../distribution/studio/validate-candidate.sh "$HOME/.local/share/hamster-foundry/foundry/candidate.env"
docker compose --env-file "$HOME/.local/share/hamster-foundry/foundry/candidate.env" \
  -f /private/path/system-resources/studio-candidate.compose.json config --quiet
```

Start candidate services, then the native backend in separate supervised terminals:

```sh
docker compose --env-file "$HOME/.local/share/hamster-foundry/foundry/candidate.env" \
  -f /private/path/system-resources/studio-candidate.compose.json up -d
./scripts/run-local.sh "$HOME/.local/share/hamster-foundry/foundry/backend.env"
```

Repeat with Local's private files. A manually created candidate container with the same name must be stopped and removed before Compose can manage its replacement; retain its named volumes and remove only candidate containers. Never run a broad installation teardown or `down -v`. The original installation containers are not part of this Compose project.

Foundry applies checked-in PostgreSQL migrations before opening the listener. Preserve applied migration checksums; add a new migration for subsequent schema changes. The build tracks the migration directory so a newly added migration is embedded in the next binary. SQLx rejects an older binary when its embedded migration set omits a version already applied to the database. Roll back with a compatible binary, or quiesce the installation and restore a consistent backup of PostgreSQL, native execution state, encrypted connector vault/key, and the corresponding runtime configuration and artifact manifest. An old executable alone is not a rollback. Restart the native process after rebuilding it, and check `GET /healthz` for `204` on both candidate origins before browser smoke. A successful listener or container restart proves availability only; qualify the workflows below separately.

## Model credential ownership

The existing managed Horde account and its normal Codex/account access service own credential refresh. Adam reads `ADAM_CHATGPT_ACCESS_FILE=/run/foundry/borrowed-access.json`; its borrowed JSON contains `auth_mode` and only `tokens.access_token`/`tokens.account_id`. Adam derives JWT expiration, rejects expired or invalid access, and never refreshes or writes the file. Do not copy refresh tokens, ID tokens, or a complete Codex authentication profile into Adam.

When the borrowed access expires, let the existing owner refresh through its normal process. Privately export only the access fields, atomically replace the staged access-only file inside the shared volume, and preserve readability by Adam's runtime user. Directory/volume mounts observe atomic replacement; a file bind mount may require an Adam restart. Verify a real model reply after replacement. Do not run a second refresh loop in Foundry, Adam, or a cloned Horde account, and do not report an expired model credential as a successful empty response.

## Browser preview forwarding

Releases runs preview/deployment containers inside the installation's Docker daemon. A browser cannot reach a nested daemon's port merely because Releases reports a ready preview. The current local setup uses a task-owned `socat` container on the deployment network to forward one exact port from `deploy-docker` to host loopback.

[The forwarder Compose file](../../../releases/compose/preview-forwarder.yaml) captures that pattern. Put `PREVIEW_FORWARDER_IMAGE` (qualified immutable socat image), `PREVIEW_FORWARDER_NETWORK`, and `PREVIEW_FORWARDER_PORT` in a private environment file, then use a distinct project name for every port:

```sh
docker compose --project-name foundry-preview-17370 \
  --env-file /private/path/preview-17370.env \
  -f ../../releases/compose/preview-forwarder.yaml config --quiet
docker compose --project-name foundry-preview-17370 \
  --env-file /private/path/preview-17370.env \
  -f ../../releases/compose/preview-forwarder.yaml up -d
```

For that example, set network `hamster-foundry_deployment` and port `17370`. Use Local's deployment network for `17470..17472`, and create separate forwarders for candidate deployment ports when needed. The listener must remain `127.0.0.1`; do not publish a wildcard port range. Existing task-owned forwarders occupy these ports, so retain them or replace only the matching forwarder before adopting the Compose declaration. Stopping a forwarder does not stop or delete the underlying preview.

Verify the actual reported preview URL from the browser and with HTTP. The forwarder does not produce checkpoint evidence, acceptance, health checks, or a release receipt.

The local preview port can be reused by a later deployment. Foundry renders the iframe only when the active coordinator evidence matches the selected validation, commit, preview ID, digest, and URL. Historical source changes remain available; an old port does not establish historical preview content.

## Smoke qualification

Use an isolated smoke identity only with an explicitly configured random `FOUNDRY_SMOKE_TOKEN` of at least 32 characters and a loopback Foundry listener. HTTP `.localhost` subdomains require this smoke configuration; literal `localhost` and loopback IP origins also support real Google authentication as described below. The `/auth/smoke` request must carry `X-Foundry-Smoke-Token`; subsequent writes use the session's `X-Foundry-CSRF` and exact `Origin`. Keep each installation's token, cookies, and evidence separate.

Run the committed browser smoke with the private environment inherited in a subshell:

```sh
(
  set -a
  source "$HOME/.local/share/hamster-foundry/foundry/backend.env"
  set +a
  npm --prefix web run test:browser
)
```

Set `CHROME_EXECUTABLE` if Chrome is installed elsewhere. This smoke creates a real thread, edits a real collaborative document, reloads durable content and a link, and rejects browser exceptions. It does not submit a Run or qualify Google sign-in.

Run document protocol smoke against the same candidate:

```sh
(
  set -a
  source "$HOME/.local/share/hamster-foundry/foundry/backend.env"
  set +a
  FOUNDRY_SMOKE_BASE=http://127.0.0.1:17310 node web/src/documents/smoke.mjs
)
```

Save its returned document ID and actor identity privately. Restart the native backend without removing PostgreSQL state, then rerun with `DOC_SMOKE_RESTORE_ID` and `DOC_SMOKE_RESTORE_ACTOR` set to those values. Local uses base port `17410`. The document smoke exercises concurrent clients, durable acknowledgments, immutable checkpoints, compaction, reload, and live revocation.

Run the focused policy smoke against the migrated isolated candidate database; its fixtures roll back:

```sh
(
  set -a
  source "$HOME/.local/share/hamster-foundry/foundry/backend.env"
  set +a
  TEST_DATABASE_URL="$DATABASE_URL" cargo test --manifest-path server/Cargo.toml --locked postgres_policy_smoke -- --ignored
)
```

The optional policy scale test is separate from this smoke and is not a routine startup gate.

Qualify the full workflow with actual backend evidence:

1. Sign in as separate invited users. Verify a private thread is absent from the other user's list/detail until a scoped grant exists, and disappears after revocation. Verify guest artifact access does not reveal organization/project directories.
2. Edit Brief/Spec/Plan through the collaborative editor; wait for saved state. Request an existing eligible approver, approve the exact current document version, and confirm later edits invalidate the approval. A reviewer cannot cancel a required review through a normal decision.
3. Choose an authorized backend-bound project. Send a real message and observe Adam's actual streamed reply/history. Exercise a scoped document read/edit tool and verify its durable CRDT result.
4. Submit a Build once with a stable operation ID. Track the real Horde Run, assigned human questions, expected commit, and signed validated checkpoint. A timeout/unknown outcome retains the operation ID for reconciliation rather than duplicating work.
5. Open the real ready preview. Confirm the UI's commit, validation ID, preview ID, artifact digest, frozen source versions, and Changes files match the actual checkpoint. Historical previews cannot be accepted as the current revision.
6. Send feedback against the exact current commit. When feedback changes sources, verify the acknowledged revision produces a new checkpoint tied to the newly frozen inputs; pending feedback must not relabel the old preview. Recheck source revocation and audience restrictions before exposing Run/history evidence.
7. Accept the exact current preview with current artifact approvals and policy. For manual policy, release using the matching acceptance operation; for auto policy, observe the real coordinator result. Check the canonical merge/deployment receipt, deployed URL, and actual health evidence. A ready preview, acceptance alone, or an empty HTTP body is insufficient.
8. Create a real Signals finding, resolve it with backend evidence, and confirm historical findings remain associated with the correct permitted revision. Preserve private receipts for each installation and record failures without converting them to success.

## Qualification recorded during assembly

| Gate | Evidence and remaining work |
| --- | --- |
| Source checks | `scripts/check.sh` passed on the assembled source. The digest-pinned Linux package started as UID 10001, served assets and `/healthz` 204, denied anonymous sessions (401), and disabled smoke identity (404) without a smoke token. |
| Workspace HTTP/Pg | Real durable thread/Brief creation, operation replay, changed-payload and stale-version rejection, safe links, reviewer assignment/approval, private filtering, and grant revocation passed against the candidate. |
| Collaborative documents | Real Yjs clients demonstrated convergence, durable acknowledgments, immutable snapshots, compaction, reload, restart restoration, and revocation. A direct guest document was readable without parent access, then disappeared after grant revocation. |
| Adam | Real model reply/history and scoped document read/edit were observed; borrowed access expiry remains an operational dependency. |
| Local Hello release | The actual v2 acceptance produced a canonical successful release on October 2. The browser displayed its accepted Version 1 as Verified after exact merge-lineage reconciliation; its real Hello preview was reachable over HTTP and preserved the greeting form/reset behavior. |
| Feedback with revised sources | Approved Brief version 2 was frozen after the original feedback acknowledgment and a fresh signed validation. Actual source changes and browser content matched the repair. Exact acceptance produced a second canonical successful release; post-merge validation matched its tree and retained the accepted source binding. |
| Signals repair resolution | The release preceding the finding was rejected. The subsequent verified repair resolved the original finding through Signals, with durable operation replay and typed resolution evidence preserved. The browser retained the finding on its historical revision and displayed it as resolved. |
| Real Google login | Both registered localhost callbacks completed with real Google sessions and subject-bound bootstrap membership. Authenticated thread creation, collaborative document editing and reload, logout revocation, and sign-in restoration passed. Existing canary threads were shared through audited, resource-bound grants. Both restarted listeners retain Google sessions and reject smoke login with 404. |
| Production installation | Not qualified by these local checks; use the system repository's readiness gates. |

Do not promote this table to a full-workflow claim until the final source, restarted processes, and all intended installation/project paths have passed the corresponding gates. Keep detailed evidence outside the repository and update the qualification status with observed results.

## Real Google authentication

Configure the exact public origin and register `<origin>/auth/callback` with the Google OAuth client. For local authentication, Foundry accepts HTTP on literal `localhost` or a loopback IP only when `FOUNDRY_BIND` also uses a loopback address. For example, `FOUNDRY_PUBLIC_ORIGIN=http://localhost:17310` and `FOUNDRY_BIND=127.0.0.1:17310` use callback `http://localhost:17310/auth/callback`. Use a different port for each installation to separate browser origins and cookie names. Cookies ignore ports, so other services on the same localhost hostname can receive them. HTTP `.localhost` subdomains remain smoke-only and cannot start Google login. Public origins require HTTPS; use a trusted local HTTPS terminator when choosing that path.

Provide both Google credentials privately and remove `FOUNDRY_SMOKE_TOKEN` for real authentication qualification. Invitations or `FOUNDRY_BOOTSTRAP_SUBJECT` bind membership to the Google subject; an email address alone does not grant admission. HTTP loopback cookies retain HttpOnly, SameSite, origin isolation, and CSRF checks; HTTPS cookies additionally use Secure and the `__Host-` prefix.

Qualify the full redirect, state/PKCE, callback, cookie, session, logout, invitation, and revocation flow with Google before calling real login complete. The assembled loopback HTTP smoke mode cannot establish that result. If Google Cloud inspection is required, use `gcloud` with an explicit project/context; Andrew performs expired CLI login in his own terminal.

## Native intelligence knowledge retrieval

Foundry's knowledge API supports lexical retrieval without an embedding service.
For semantic retrieval, install the PostgreSQL `vector` extension before applying
the intelligence migrations. They create a 1536-dimensional cosine HNSW index
when the extension is present. Applied migration checksums are immutable: an
installation that enables the extension later needs an additive schema upgrade,
not a rerun or edit of an applied migration.

Configure `FOUNDRY_EMBEDDING_URL`, `FOUNDRY_EMBEDDING_PROVIDER`,
`FOUNDRY_EMBEDDING_MODEL` and a separate `FOUNDRY_EMBEDDING_SECRET` through private
operator configuration. The secret must be at least 32 characters. The endpoint
must be private, or HTTPS on a host explicitly listed in
`FOUNDRY_EMBEDDING_TRUSTED_HOSTS`. Redirects and ambient proxies are disabled.
The adapter uses an OpenAI-compatible embedding response, requests 1536 float
dimensions, and enforces bounded request, response and timeout limits.

Authorized `knowledge.index` operations retain the provider, model, source
version, digest and indexing actor. Retrieval rejects superseded or deleted
records and filters acting identity and destination audience before context
assembly. Replacing the embedding provider requires reindexing under its new
provider/model identity. Lexical retrieval remains available when the service or
optional index is unavailable. A deterministic embedding fixture qualifies
transport and storage only; it does not establish semantic model quality.

## Native finding routines

A native `automation.request` can propose `intent: "routine"`,
`action: "agent.invoke"` and `trigger: {"kind":"signals.finding.created.v1"}`
without calendar fields. Foundry freezes the existing verified work, release,
sources and event cursor before assigned human authorization. The model cannot
supply that binding. Read-only proposals prohibit feedback; authorized feedback
remains limited to the exact finding and original work. Acceptance, release and
finding resolution require their own owning authority.

The private signed `signals.ingest` broker accepts only a bounded limit of 1–20.
It reserves committed owning events in the durable inbox and reuses the existing
routine occurrence and budgeted invocation. Replay keeps the original event,
occurrence and command identity. Revoked, expired or changed scopes pause without
repeated owner calls. After confirmed feedback, only the original invocation's
bounded completion remains available; its approval does not refresh for a new
baseline. The native handler continues ordinary claims if ingestion times out.

Migration 0026 adds event metadata and makes calendar columns nullable for event
routines. Quiesce the target and retain a consistent database backup before
installation. A runtime embedding only migrations through 0025 cannot reopen the
migrated database; rollback requires a compatible runtime or restoration of the
retained pre-upgrade database. The isolated PostgreSQL/HTTP failure fixture does
not qualify a live finding, model-driven repair or verified resolution.

## Retained native runtimes

Keep a retained runtime available at its original URL with its original state
and application revision. Run the new package at a separate URL/state directory;
change `FOUNDRY_ORGANIZATION_EXECUTION_JSON` only for new work. Persisted
conversation ownership remains unchanged. Native invocation and routine creation
freeze the owning execution profile, and dispatch filters work by that owner.

For an older native binary whose private broker assertions lack runtime identity,
configure `FOUNDRY_RETAINED_ORGANIZATION_EXECUTION_JSON` as an organization-ID map
of explicit retained profiles. Each profile contains `runtimeUrl`,
`applicationId`, `applicationRevision`, `tenantId` and `projectId`. It contains no
credentials. A legacy row can resolve an actual originating conversation or this
explicit retained profile; missing ownership fails closed rather than following
the new default. Keep the retained configuration while its conversations and work
still exist. New native binaries sign their fixed listener ownership and verify
returned claims before local dispatch or cancellation.

Migration 0027 adds nullable `runtime_owner` profiles to native invocations and
routines. It does not guess or rewrite old owners. Retain a consistent database
backup before upgrading; an older runtime cannot reopen the advanced migration
ledger. Qualify both a retained conversation and a new conversation against their
own listeners before retiring any runtime.

## Organization-owned protected sources

An outbound provider defaults to personal ownership. Set its server-owned
`ownership` to `organization` only for an organization-managed source. A Chief
read creates an immutable scoped connection request; an authenticated
organization administrator approves the recorded actors, audience, source,
runtime and expiry through the existing challenge page. Approval does not grant
conversation or source access. Subsequent eligible reads reuse the same native
App credential while retaining their own operation and callback identities.

Every use rechecks membership, source access, destination audience, policy,
runtime ownership, expiry and revocation, including reads with a cached token.
An administrator whose administrative permission has been revoked cannot keep
an existing approval effective. Personal credentials and their provider hashes
remain compatible. Organization ownership never turns a user into an App
principal or bypasses a missing source permission.

Migration 0028 adds the organization grant and binding reference. Quiesce Foundry
and back up PostgreSQL before installing it. A binary embedding only migrations
through 0027 cannot reopen the advanced ledger; restore the consistent backup or
use a compatible binary for rollback. The PostgreSQL/HTTP and native SDK OAuth
fixtures qualify guarded failure boundaries, not a live provider journey.

## System source migration qualification (2026-10-03)

The application imported reviewed Foundry commit `6a7f76f2fb5d143ec1d36aa9a6c1d3ead63a4962` and the isolated settings-layout change from `d216d79d846704c212836d45e9e1b0efe5697f78`. `source-import.json` records every source and destination content hash, the relocated composition sources, and explicit edits. Cargo and npm dependency locks remain byte-for-byte unchanged.

`apps/studio/scripts/check.sh --qualify` passed with a dedicated scratch PostgreSQL database and Studio listener: 45 ordinary Rust tests, 224 frontend tests, 29 PostgreSQL regressions, TypeScript/Vite build, and the real browser/document suites. A separately staged PostgreSQL challenge-lifecycle test also passed. The supported suite excludes only the explicitly deferred Slack outreach fixture; it does not claim provider or Google-login qualification.

Browser verification covered authenticated workspace/thread creation, durable collaborative edits and links, and no browser exceptions. Two independent Yjs clients converged, immutable checkpoints survived subsequent edits, 70 updates compacted and reloaded, and revocation closed the editor and denied HTTP access. Restarting the scratch backend from an unrelated working directory restored the compacted document and updates.

The relocated Docker context built image `sha256:c0fa35118a0bb3e24f713848d11e27e9c51a05d66c2e868da7e0b746e513949a`. Its digest-pinned scratch container ran as UID/GID `10001`, applied embedded migrations, served Studio assets, returned health `204`, denied anonymous sessions (`401`), and disabled the smoke identity endpoint (`404`). This source migration evidence is separate from installation cutover and the native-agent-to-verified-release journey.
