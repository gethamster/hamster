# Dedicated Studio identity

Every independent, local, Studio and hosted Studio installation requires its own
Zitadel instance and identity database. Zitadel owns passwords, passkeys, MFA,
recovery and upstream identity providers. Studio owns the login/security screens,
application identity mapping, opaque sessions and workspace authorization. The
identity database is separate from Studio's database even when both use the same
PostgreSQL server. Existing native credential rows remain preserved for explicit
migration; the installer no longer creates a competing native password store.

The pinned provider is Zitadel 4.20.0-system.3, source commit
`bd0b1718c110e4262b4f78d43b8192f242525787` in
[the System provider fork](https://github.com/gethamster/oss-zitadel).
It retains upstream 4.20.0, accepts EdDSA API access tokens, and supports
discoverable passkey challenges through the Session API so selecting a passkey
authenticates the account in one browser confirmation. Password-change notifications
carry no action link, the email template hides its button when a message has no link,
and an instance still storing the previous default email template gets the current one
(a setup step). Issuer, expiry, signature
and API authorization checks remain enforced. The AGPL-3.0 license and corresponding source remain available.
The container image is pinned in
[run.py](run.py). The installer never resets databases, replaces master keys,
changes database-role passwords or silently adopts foreign resources.

## Provision an existing container installation

The helper prints a reviewable action manifest by default and creates no files,
credentials, databases, clients, grants or processes until `--apply` is supplied.
Use the installation owner's existing PostgreSQL container and network.

```sh
python3 apps/studio/deploy/identity/run.py \
  --state-dir /private/installation/identity \
  --postgres-container OWNED_POSTGRES_CONTAINER \
  --postgres-admin-user OWNED_POSTGRES_ADMIN \
  --network OWNED_NETWORK \
  --studio-origin http://localhost:18880 \
  --port 18883 --name studio-identity \
  --database studio_identity --role studio_identity
```

After reviewing the credential and access changes, repeat the command with
`--apply`. State must live outside the checkout in a private directory. Runtime
credentials go to private regular files; none are printed. Database roles carry
an ownership marker derived from that state directory. Repeating the same command
retains the database, master key, service key, subjects, project and client ID.
Conflicting ownership, callbacks, origins or provider images fail closed.

For a fresh Standalone installation using `--identity-mode hosted`, the private
`setup-token` commissions the first recovery administrator when no bootstrap
subject is configured. Follow [first-owner setup](../../../../docs/install.md#standalone-first-owner-setup).
Subsequent registration remains disabled. A configured bootstrap subject always
uses the existing SSO owner path, not setup.

For a System host-Docker installation, attach the identity container to that
installation's private network with the alias `identity.system.svc.cluster.local`.
Set the alias in the identity service's network configuration, or connect a
container that is not yet attached:

```sh
docker network connect --alias identity.system.svc.cluster.local \
  OWNED_SYSTEM_NETWORK OWNED_IDENTITY_CONTAINER
```

Keep the original loopback API origin and public issuer in `backend.json`.
The installer validates these values before translating only the loopback HTTP
API address to the provider's private port 8080. The public issuer, browser
callbacks, client IDs and credentials remain unchanged. Explicit HTTPS API
origins are retained and must be reachable from the Studio container.

Historical native receipts retain their original structural validation for status,
stop and signed-baseline adoption; new installation/update catalogs require the
dedicated identity service. Upgrading preserves prior processes and private
configuration while adding the new service.

The helper writes `backend.env` for the local launcher and `backend.json` for
installation integration. These files contain `STUDIO_ZITADEL_API_URL` (the
private API origin), `STUDIO_OIDC_ISSUER` (the public canonical issuer),
`STUDIO_ZITADEL_SERVICE_KEY_FILE`, `STUDIO_OIDC_CLIENT_ID`,
`STUDIO_ZITADEL_ORG_ID`, `STUDIO_ZITADEL_PROJECT_ID`, `STUDIO_IDENTITY_MODE`
and the private first-owner `STUDIO_IDENTITY_SETUP_TOKEN_FILE`.
`STUDIO_IDENTITY_ROLE_SYNC` defaults to `false` for independent administration.
Explicit role synchronization requires the exact project and organization;
account roles confer no workspace permissions by themselves.

The provisioning service account has `IAM_OWNER`, `IAM_LOGIN_CLIENT` and
`IAM_ADMIN_IMPERSONATOR` only in its dedicated
instance. Keep its key server-side. The Studio browser client uses authorization
code and PKCE with an exact `/auth/callback` URI and no client secret. The
helper registers separate Studio, runtime and sandbox-owner principals, an API
introspection client, and a confidential agent exchange client. It selects
Ed25519 instance signing on new installations, until every verifier that accepts RSA
(Studio, sandbox access, the agent and OpenShell) is released on every track, and enables agent impersonation
while preserving the existing iframe policy. Restarts preserve the installed issuer's
active signing key. Rotate existing keys separately, after updating consumers and
allowing their public-key caches to refresh; keep old public keys until all tokens
they signed have expired. It sets the default password policy to at least 12 characters without character-class requirements, enables the Argon2 verifier for
explicit legacy hash imports and sets access/ID-token lifetimes to five minutes.

## Native installation

Portable native profiles use a native provider archive. They do not acquire a
Docker dependency. Upstream Zitadel 4.20.0 hardcodes a wildcard listener, so its
unmodified binary cannot provide a private native administrative API.
[build-native.py](build-native.py) verifies the exact upstream source archive,
patches the listener to `127.0.0.1`, gives the regular build the shared-port
listener of upstream's integration build (`SO_REUSEPORT`, so the next identity
process can bind the port while the serving one still answers), makes its REST
gateway call its own process's gRPC server through an in-memory listener (upstream
dials `localhost:<port>`, which on a shared port can reach the other process and
fail when that one stops), runs upstream's
pinned API build and records the binary hash and both patches' provenance
(`listenerPatchSha256`, `sharedPort`, `sharedPortPatchSha256`) in `identity-build.json`.

```sh
python3 apps/studio/deploy/identity/build-native.py \
  --work-dir /private/task-cache/zitadel-build \
  --output /private/release-inputs/zitadel
```

The native runner accepts `--native-binary /verified/archive/bin/zitadel`,
`--psql /verified/postgresql/bin/psql`, `--postgres-host 127.0.0.1`,
`--postgres-port OWNED_POSTGRES_PORT` and
`--postgres-admin-service-file /private/installation/identity-postgres.service`
in place of `--postgres-container`. The libpq file must contain a
`[studio_identity_admin]` connection, including its existing privileged database
credentials. Neither PostgreSQL credentials nor the master key enter command
arguments. The runner rejects a binary without the matching loopback build
receipt. The existing native service owner must control launch, stop and restart.
Under that owner (`--foreground`) each launcher starts and owns its own provider
process and forwards termination to it alone, so an update can run the next
launcher beside the serving one; a one-off launch without `--foreground` reuses
the recorded process instead.

A complete native release must include the measured `zitadel` archive, a dedicated
`identity` service, and readiness after PostgreSQL and before Studio. The source
pin and source checksum live in [build-native.py](build-native.py); measured
archive receipts belong to the release. Supplying environment settings alone does not
qualify a complete native installation. [assemble-native.py](assemble-native.py) adds the measured archive, foreground
identity service, private libpq service file and readiness to an existing catalog.
The native installer renders ports/origins from the selected installation, starts
PostgreSQL before the identity service and launches the original verified Studio
binary through an embedded private-configuration wrapper. The wrapper waits for
`backend.json`, validates its file owner/type/permissions/size and exact setting
names, then preserves the binary's arguments, environment and working directory.
Python 3 is the existing native profile interpreter, declared on the identity
service. The provider process remains under that service's foreground lifecycle.

```sh
python3 apps/studio/deploy/identity/assemble-native.py \
  --catalog /private/release-inputs/existing-native-catalog.json \
  --identity-archive /private/release-inputs/system-zitadel-darwin-arm64.tar.gz \
  --studio-origin http://localhost:17410 --identity-port 17481 \
  --output /private/release-inputs/native-with-identity.json
```

## Verify and preserve state

```sh
python3 apps/studio/deploy/identity/smoke.py --state-dir /private/installation/identity
python3 apps/studio/deploy/identity/backup.py \
  --state-dir /private/installation/identity \
  --output /private/backups/identity-before-upgrade.tar
```

The smoke uses real discovery, PKCE metadata, machine authentication, LoginV2,
client callbacks, token lifetimes and invalid-token rejection. It does not enroll
people. Browser qualification separately exercises Studio's actual login and
security screens using approved disposable identities.

The backup contains a PostgreSQL custom-format dump and the master/service/setup
keys needed to recover it. It is private and never overwritten. Store a verified
copy outside the host before an upgrade. Run setup once with the new pinned
binary before runtime, then check discovery, login, existing factors, sessions
and client IDs. Use `start-from-setup` for existing instances; do not rerun init
as an upgrade strategy. Follow the provider's version-specific upgrade notes.

A binary rollback is safe only when the signed release and identity schema permit
it. Otherwise restore the backup into a separately approved replacement identity
database and recover the matching master key before switching traffic. Never
reset an existing identity store or overwrite the only recoverable copy.

## Public and private routes

Publish discovery, `/oauth/v2`, `/oidc/v1` and upstream-provider callbacks under
`/idps` through the authenticated user-facing host. Administrative, management,
user and session APIs remain reachable only over loopback or the installation's
private network. Preserve the public issuer authority in the forwarded Host
header. Studio calls the private API; the browser never receives the machine key.

[deploy-single-identity.py](../../scripts/deploy-single-identity.py) attaches an
already prepared identity sidecar to an existing Kubernetes Studio deployment.
It does not provision the sidecar or database. It prints a plan before `--apply` and requires an explicit project,
context, account, namespace, digest-pinned image and prepared private Secrets.
Production changes and tenant provisioning use their owning release workflow.

## Existing third-party integration: RustFS

System already composes RustFS 1.0.1, whose pinned source supports confidential
OIDC authorization code with S256 PKCE and `client_secret_post`. Use a separate
project/client with `projectRoleCheck=true`, an explicit project grant and the
exact callback `/rustfs/admin/v3/oidc/callback/default`. RustFS requires flat
string/array policy claims; Zitadel's nested project-role object cannot be mapped
directly. A project grant check plus fixed `readonly` policy is suitable for an
isolated protocol fixture. A shipped integration needs its installation's scoped
S3 policy mapping and must preserve existing knowledge-store credentials/data.

For the fixture, configure `RUSTFS_IDENTITY_OPENID_ENABLE=on`,
`RUSTFS_IDENTITY_OPENID_CONFIG_URL`, `RUSTFS_IDENTITY_OPENID_CLIENT_ID`,
`RUSTFS_IDENTITY_OPENID_CLIENT_SECRET`,
`RUSTFS_IDENTITY_OPENID_REDIRECT_URI`,
`RUSTFS_IDENTITY_OPENID_REDIRECT_URI_DYNAMIC=off`,
`RUSTFS_IDENTITY_OPENID_ROLE_POLICY=readonly`,
`RUSTFS_BROWSER_REDIRECT_URL` and the exact issuer origin in
`RUSTFS_OUTBOUND_ALLOW_ORIGINS`. Verify granted login, ungranted denial,
wrong-audience rejection and fresh-login denial after grant revocation. Creating
this extra client/grant and changing an existing service's access configuration
are separate explicit actions from preparing the Studio client.

Provider references: [Zitadel upgrade phases](https://zitadel.com/docs/self-hosting/manage/updating_scaling),
[Zitadel database ownership](https://zitadel.com/docs/self-hosting/manage/database),
[RustFS OIDC](https://docs.rustfs.com/en/security-compliance/oidc).


The approved isolated qualifier is `rustfs-oidc.py`. Its default prints a plan;
`--apply` prepares only its new fixture, and `--apply --verify` exercises the
actual RustFS → Studio LoginV2 → Zitadel → RustFS code/PKCE path, S3 read/write
policy and fresh-login denial after revoking its own fixture project grant.
It writes `service-oidc.json` and a separate private `client-secret` file for the
installer. Supply the absolute contract path as
`SYSTEM_RUSTFS_OIDC_CONFIG_FILE` in the existing private installation JSON.
The contract has these fields:

```json
{
  "issuer": "https://identity.example",
  "project_id": "EXACT_RUSTFS_PROJECT_ID",
  "client_id": "EXACT_RUSTFS_CLIENT_ID",
  "client_secret_file": "/private/installation/rustfs-client-secret",
  "public_origin": "https://rustfs.example"
}
```

The installer validates private regular-file ownership and projects the binding
only into the existing RustFS service. Native profiles receive its OIDC environment;
container compositions receive a private raw env file, which requires Compose
2.30 or later to preserve literal secret characters. Both paths preserve machine
S3 access keys, existing data mounts and other explicit egress origins. An absent
contract creates no service client, provider grant or OIDC configuration. This
representative binding uses the exact dedicated project's audience because the
pinned provider emits that audience in its ID token. Other projects remain outside
the trusted audience list.

The pinned RustFS callback issues STS credentials with a one-hour lifetime.
Revoking the identity project grant denies a fresh login; already-issued read-only
STS credentials remain usable until their expiration. The live fixture confirmed
that distinction. The supported callback currently hardcodes this duration;
no unsupported TTL setting or immediate issued-token revocation is claimed.
Production integration must account for that residual access bound and provide
its intended scoped S3 policies. WALGIT and sandbox service trust remain under
their existing separate protocols.
