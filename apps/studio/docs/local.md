# Local runtime overview

See [the complete candidate runbook](local-runtime.md) for startup, recovery, qualification status, and preview forwarding. This page summarizes the configuration contract.


Build the backend with `cargo build --manifest-path server/Cargo.toml --locked` and frontend with `npm --prefix web ci && npm --prefix web run build`. Run `scripts/run-local.sh` with an operator-owned private environment file. PostgreSQL migrations run transactionally before the listener starts. `../../foundations/compose/studio-postgres.yaml` starts a digest-pinned, loopback-only database with credentials in a separate private environment file.

Studio owns its PostgreSQL data, browser sessions and resource policies. Dedicated-identity browser sessions last 18 hours and renew automatically while Studio is open in a visible tab. Renewal preserves the browser session and its original authentication time, so sensitive account changes still require a recent sign-in. Runtime credentials, signing keys, databases and model transcripts never belong in this repository. Use distinct databases and origins for each installation. The development smoke identity endpoint is enabled only by an explicit long random token and a loopback listener; it is not Google authentication and must never be enabled on a deployed network listener.

## Independent local sign-in

Each local installation uses its own dedicated Zitadel service. Studio provides
email/password signup and sign-in, with Hamster and Google shown only when those
providers are configured. No Dashboard account is required.

Follow [the identity deployment guide](../deploy/identity/README.md) to prepare
the installation's identity service and its private configuration. The first
owner uses a setup token when the installation requires one. Later local signups receive separate
workspaces and do not gain installation administration or existing team access.
Hosted instances offer direct password and passkey sign-in when their identity
policy enables the method. The identity must already have instance access or a
current invitation or tenant role. Hamster is a secondary sign-in option. Its
account chooser identifies the target instance and lets the person continue with
the current account or choose another account for that sign-in.

Re-inviting the same identity renews the existing workspace invitation. The
identity invitation API returns that row's stored `invitationId`, which can be
used to revoke it.

In **Settings → Security**, an authenticated user can add a password to their
existing account. This changes no user identity, email, membership, or provider
binding. Changing an existing password requires the current password. Passwords,
passkeys, MFA, and recovery belong to the dedicated identity service; Studio's
retired native-password endpoints are not used.

Password sign-in, account-selected passkey sign-in, and password recovery resolve
the account’s email address or username within the instance’s identity organization. Accounts connected through Hamster can use
their email even when the instance assigns an internal username. Recovery sends
a link only when exactly one account matches.

Use **Settings → Security → Connect Hamster** (or another configured provider)
to add that sign-in method to an existing account. Connection requires a recent
local sign-in and successful authentication with the external provider. Matching
email addresses alone never link accounts or create workspace access.

Passkey sign-in and browser autofill do not require an email. The dedicated
identity service issues a discoverable credential challenge, identifies the
selected account, and verifies its assertion in one browser confirmation before
creating a session. New passkeys request discoverable credentials. For an older
passkey that does not appear in autofill, enter the account email before choosing
**Sign in with a passkey**, or add a new passkey in **Settings → Security**.

Sign-in can return the member to the page that sent them. `/auth/login?next=<path>`
accepts only an agent's pending consent, `/oauth/authorize?…`, or a thread
preview's open page, `/sandbox-previews/open/<lowercase thread UUID>/<port>`, and
checks the path when the sign-in starts and again when it completes. Only the
dedicated identity service honors `next`; other sign-in modes land on Studio's
home page.

The instance form sends its current page as `returnPath` with password, passkey,
and provider requests. Studio validates that destination as a same-origin page
and retains it in browser-bound provider and MFA flows. Provider cancellation,
access refusal, and expired attempts return to that page with a recoverable
sign-in message. A retry creates a fresh provider request. Choosing **Use another
Hamster account** starts that request with `useAnotherAccount: true`. The upstream
OIDC authorization uses `prompt=login` so Dashboard opens its credential form
without reusing the current account. Other Dashboard tabs retain their session.

`GET /auth/config` exposes the configured `STUDIO_DISPLAY_NAME` and origin as
`instance`, plus
policy-derived `methods.password` and `methods.passkey` booleans. The provider
list includes only enabled external methods. Authentication refusal returns
HTTP 403 with `code: "access_denied"`; expired browser bindings use
`login_expired`.

## Studio Desktop sign-in

The desktop app opens the instance’s `/auth/desktop/authorize` in the
system browser with a random `state`, S256 `code_challenge`, and
`redirect_uri` of `http://127.0.0.1:<port>/callback`. The listener is
temporary and uses an OS-assigned port. The browser follows the instance's
normal sign-in, then confirms the account to use. Studio redirects with
`code` and `state`, or `error=access_denied` and `state` after cancellation.

The app sends `POST /auth/desktop/exchange` with the exact instance `Origin`
and a JSON body containing `code`, `code_verifier`, and the same
`redirect_uri`. A code lasts at most 60 seconds and can be redeemed once.
The exchange issues a separate Studio session cookie. The app uses
`GET /auth/session` to read the account and CSRF token, the ordinary human
API for workspace operations, and `POST /auth/logout` to revoke its own
session.

## Configuration

Required: `DATABASE_URL`, canonical `STUDIO_PUBLIC_ORIGIN`. Optional listener and assets: `STUDIO_BIND`, `STUDIO_WEB_DIR`, `STUDIO_INSTALLATION`, `STUDIO_DISPLAY_NAME`.
Hosted tenants receive `STUDIO_DISPLAY_NAME` from their registered display name.
Installations without a display name use “Studio”.

Configure optional Google or Hamster sign-in through the dedicated identity service and Studio’s **Settings → Sign-in**. Register the provider’s exact callback with the upstream authority. Email equality does not link accounts or establish membership. Authenticated sessions remain bound to active membership and current policy.

Current service URLs include `STUDIO_HARNESS_URL`, `STUDIO_RELEASES_URL`, and `STUDIO_SIGNALS_URL`. The retained Run adapter uses `STUDIO_HORDE_URL` and `hordeToken`; configure these only for an installation that still uses that integration. Transport is HTTPS or explicitly supported private service/loopback HTTP. `STUDIO_HARNESS_SERVICE_SECRET` and `STUDIO_HARNESS_SERVICE_AUDIENCE` must match the configured Adam service adapter. `STUDIO_BACKEND_CREDENTIALS_JSON` maps installed backend project IDs to trusted `organizationId`, `tenantId`, optional `hordeToken`, `releasesToken`, `signalsToken` and server-owned `repo`. Organization administrators cannot bind another organization's backend scope.

Signals for a project with no backend connection uses the entry keyed
`system-operations`, the installation's own Signals connection, which the SRE
standalone runtime and the hosted tenant manager write (an installation set up any
other way has none unless an operator adds it), when its `organizationId` is the
project's organization: the Signals
project is the Studio project UUID under that entry's `tenantId`. Entries keyed by a
project stay authoritative unless the project already issued a credential under the
instance's scope, which Studio keeps (`project_telemetry_scopes`). Delivery, Releases
and agent routing never use the `system-operations` entry for a project.

An operator can set `signalsConnection` on a backend project entry to connect
one exact Studio project to a private Signals backend. See the
[Platform Operations setup](../../../docs/telemetry.md#platform-operations-in-foundry).

Optional managed Releases uses `STUDIO_MANAGED_RELEASES_URL` for the private
`oss-releases managed-serve` API. This endpoint is independent of
`STUDIO_RELEASES_URL`; setting one never enables the other. The selected project's
`releasesToken` must match that managed service and its explicit tenant/project
allowlist. Keep both endpoints and tokens in private installation configuration.

The workspace **Releases → Builds** view reads the existing project source configuration and can
enable or disable build-only execution, update the source-controlled recipe,
platform, and required checks, inspect execution and publication results, and
download retained artifacts. Source identity and credential references stay with
the owning service. A project without a managed source configuration stays off.
Publication destinations and deployment remain service configuration; existing
publication modes are shown without activating unfinished settings controls.

`STUDIO_ACCEPTANCE_KEY` is a base64-encoded 32-byte key matching Releases' `RELEASES_STUDIO_ACCEPTANCE_KEY`. Configure `RELEASES_STUDIO_PROJECTS_JSON` for the migrated tenant/project pairs; these projects reject legacy Adam acceptance proofs. Other projects retain their existing v1 behavior.

## Runtime layout

Use the selected installation's recorded ports and state paths. The native
System agent runs in OpenShell; Studio and its data remain independently owned.
Do not reproduce former candidate port tables or copy a live execution database.
See [runtime operation](local-runtime.md) for restart and ownership boundaries.

## Verification

`./scripts/check.sh` runs formatting, Rust type checking, Rust unit tests, frontend unit tests, and the production frontend build. `./scripts/check.sh --database` runs the database checks against an isolated `TEST_DATABASE_URL`.

The dedicated-identity browser check uses an isolated installation and disposable
credentials supplied through a private file:

```sh
STUDIO_IDENTITY_BROWSER_ORIGIN=http://localhost:18880 \
STUDIO_IDENTITY_TEST_USER_FILE=/private/path/test-user.json \
node web/tests/dedicated-identity.browser.mjs
```

Never supply a real user's password to automation. The installation owner controls
the fixture lifecycle and cleanup.
