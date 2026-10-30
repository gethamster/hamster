# Local runtime overview

See [the complete candidate runbook](local-runtime.md) for startup, recovery, qualification status, and preview forwarding. This page summarizes the configuration contract.


Build the backend with `cargo build --manifest-path server/Cargo.toml --locked` and frontend with `npm --prefix web ci && npm --prefix web run build`. Run `scripts/run-local.sh` with an operator-owned private environment file. PostgreSQL migrations run transactionally before the listener starts. `../../foundations/compose/studio-postgres.yaml` starts a digest-pinned, loopback-only database with credentials in a separate private environment file.

Studio owns its PostgreSQL data, browser sessions and resource policies. Runtime credentials, signing keys, databases and model transcripts never belong in this repository. Use distinct databases and origins for each installation. The development smoke identity endpoint is enabled only by an explicit long random token and a loopback listener; it is not Google authentication and must never be enabled on a deployed network listener.

## Independent local sign-in

Studio can create and use a local account without the Dashboard, Google, or any
external identity provider. The local launcher and local installation profiles
enable this mode only on canonical loopback origins and listeners. A private
setup-code file protects first-user enrollment; a random visitor cannot claim an
existing store.

For a source checkout, build the backend and frontend, put `DATABASE_URL`,
`FOUNDRY_BIND=127.0.0.1:17410`, `FOUNDRY_PUBLIC_ORIGIN=http://localhost:17410`, and
`FOUNDRY_WEB_DIR` in a mode-0600 environment file inside a mode-0700 directory.
Run `scripts/run-local.sh /private/path/backend.env`. The launcher generates or
reuses `studio-local-setup-token` beside that file and prints its path, not its
contents. Open the local URL and enter that setup code, a name, username and a
password of at least 12 bytes. The code can initialize only an empty store.

For an existing installation, sign in with its existing account and open
personal **Settings → Local sign-in** to add a local password to the same user. The form does not edit a username,
email, or external identity. This preserves organizations, roles and history. With one enrolled local account, the login screen asks only for its password.
Existing handle-based sign-in remains supported. Changing an existing
local password requires the current password and revokes its other local sessions.
There is no unauthenticated password-reset or existing-account takeover endpoint.

Local passwords are stored as salted Argon2id hashes. Sessions and CSRF use the
normal Studio controls. Local grants apply only to explicitly local ownership;
adding or revoking an optional hosted identity does not grant unrelated
organizations or remove independent local access. Revoked local memberships and
credentials still revoke access.

Connecting an external account is optional: configure a registered OIDC provider
only when wanted. It appears beside local sign-in and is never selected
implicitly. `FOUNDRY_LOCAL_AUTH=false` explicitly disables local authentication.
Hosted or tenant-federated profiles retain their existing authentication policy.
Model execution and external integrations still require their own configured
providers; local account setup, editing and persistence do not.

## Configuration

Required: `DATABASE_URL`, canonical `FOUNDRY_PUBLIC_ORIGIN`. Optional listener and assets: `FOUNDRY_BIND`, `FOUNDRY_WEB_DIR`, `FOUNDRY_INSTALLATION`.

Optional Google sign-in requires `FOUNDRY_GOOGLE_CLIENT_ID`, `FOUNDRY_GOOGLE_CLIENT_SECRET`, registered HTTPS callback `<public-origin>/auth/callback`, a trusted local TLS terminator, and explicit Google-subject invitations or `FOUNDRY_BOOTSTRAP_SUBJECT`. Email does not establish membership. Authenticated sessions remain bound to current organization invitations, active membership and current policy.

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

The standalone regression uses a disposable database, real local authentication,
workspace edits, restart, and revocation checks. It never calls `/auth/smoke`:

```sh
python3 server/tests/local_standalone_smoke.py \
  --binary server/target/debug/foundry \
  --postgres-container <test-postgres-container> --web-dir web/dist
```

Supply the test PostgreSQL control URL as `TEST_DATABASE_URL`. Add
`--run-rust-regression` for the deterministic password-rotation test. For the
browser check, start the same command with
`--browser-fixture /private/tmp/studio-local-fixture.json`, then run
`STUDIO_LOCAL_BROWSER_FIXTURE=/private/tmp/studio-local-fixture.json node web/tests/standalone-local.browser.mjs`.
The browser test uses only that disposable loopback installation and rejects
outside requests. Write `stop` to the fixture's `.control` file afterwards; the
owner stops its process and removes its test database.
