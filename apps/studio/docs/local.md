# Local runtime overview

See [the complete candidate runbook](local-runtime.md) for startup, recovery, qualification status, and preview forwarding. This page summarizes the configuration contract.


Build the backend with `cargo build --manifest-path server/Cargo.toml --locked` and frontend with `npm --prefix web ci && npm --prefix web run build`. Run `scripts/run-local.sh` with an operator-owned private environment file. PostgreSQL migrations run transactionally before the listener starts. `../../foundations/compose/studio-postgres.yaml` starts a digest-pinned, loopback-only database with credentials in a separate private environment file.

Studio owns its PostgreSQL data, browser sessions and resource policies. Runtime credentials, signing keys, databases and model transcripts never belong in this repository. Use distinct databases and origins for each installation. The development smoke identity endpoint is enabled only by an explicit long random token and a loopback listener; it is not Google authentication and must never be enabled on a deployed network listener.

## Configuration

Required: `DATABASE_URL`, canonical `FOUNDRY_PUBLIC_ORIGIN`. Optional listener and assets: `FOUNDRY_BIND`, `FOUNDRY_WEB_DIR`, `FOUNDRY_INSTALLATION`.

Google requires `FOUNDRY_GOOGLE_CLIENT_ID`, `FOUNDRY_GOOGLE_CLIENT_SECRET`, registered HTTPS callback `<public-origin>/auth/callback`, a trusted local TLS terminator, and explicit Google-subject invitations or `FOUNDRY_BOOTSTRAP_SUBJECT`. Email does not establish membership. Authenticated sessions remain bound to current organization invitations, active membership and current policy.

Backend URLs: `FOUNDRY_ADAM_URL`, `FOUNDRY_HORDE_URL`, `FOUNDRY_RELEASES_URL`, `FOUNDRY_SIGNALS_URL`. Transport is HTTPS or explicitly supported private service/loopback HTTP. `FOUNDRY_ADAM_SERVICE_SECRET` and `FOUNDRY_ADAM_SERVICE_AUDIENCE` must match the configured Adam service adapter. `FOUNDRY_BACKEND_CREDENTIALS_JSON` maps installed backend project IDs to trusted `organizationId`, `tenantId`, optional `hordeToken`, `releasesToken`, `signalsToken` and server-owned `repo`. Organization administrators cannot bind another organization's backend scope.

`FOUNDRY_ACCEPTANCE_KEY` is a base64-encoded 32-byte key matching Releases' `RELEASES_FOUNDRY_ACCEPTANCE_KEY`. Configure `RELEASES_FOUNDRY_PROJECTS_JSON` for the migrated tenant/project pairs; these projects reject legacy Adam acceptance proofs. Other projects retain their existing v1 behavior.

## Local candidate layout

| Service | Foundry | Local |
| --- | --- | --- |
| Foundry backend / frontend | 17310 | 17410 |
| Headless Adam | 17311 | 17411 |
| Horde bridge | 17312 | 17412 |
| PostgreSQL | 17313 | 17413 |
| Releases | 17314 | 17414 |
| Signals | 17315 | 17415 |

Candidates use separate PostgreSQL, Adam, Releases and Signals data. Horde is quiesced before copying its SQLite database with the backup API and its workspaces. Its original volumes remain available for recovery. Keep one owner of model credential refresh active. Run previews and deployments use separate candidate names and ports; a successful preview or Helm rollout does not establish production readiness.

## Verification

`./scripts/check.sh` runs formatting, Rust type checking, Rust unit tests, frontend unit tests, and the production frontend build. Browser smoke uses `npm --prefix web run test:browser` with the private candidate environment. `web/src/documents/smoke.mjs` exercises real concurrent Yjs clients; its restore mode checks durable state after restarting the backend. Database policy tests are explicitly enabled with `TEST_DATABASE_URL`; fixtures roll back. Keep evidence honest: smoke identity, actual Google login, provider delivery, validated Run, accepted immutable preview and verified release are separate gates.
