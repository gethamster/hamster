# Shared hosted sign-in

Studio owns external identity, browser sessions, and Casbin authorization. The
hosted dashboard uses the same `foundry` binary with its own PostgreSQL database.
Customer instances use their own database and receive a host-only session from
the dashboard. There is one registered OAuth callback per configured provider:
`https://tryhamster.dev/auth/callback`. Tenant hosts do not need OAuth clients.

## Configuration

All instances retain `DATABASE_URL`, `FOUNDRY_BIND`, `FOUNDRY_PUBLIC_ORIGIN`, and
`FOUNDRY_WEB_DIR`. Apply migrations through the existing executable startup.

| Instance | Additional configuration |
| --- | --- |
| Dashboard | `FOUNDRY_FEDERATION_MODE=dashboard`; `FOUNDRY_FEDERATION_PLATFORM_TOKEN` (at least 32 bytes); normal Google client variables or the provider list below |
| Tenant | `FOUNDRY_FEDERATION_MODE=tenant`; `FOUNDRY_FEDERATION_DASHBOARD_ORIGIN=https://tryhamster.dev`; private `FOUNDRY_FEDERATION_DASHBOARD_API_ORIGIN`; `FOUNDRY_FEDERATION_TENANT_ID`; `FOUNDRY_FEDERATION_ORGANIZATION_ID`; unique `FOUNDRY_FEDERATION_TENANT_TOKEN` |
| Standalone | Leave federation mode unset. Existing Google configuration and browser sessions remain compatible. Configure the provider list to use a different OIDC provider. |

`FOUNDRY_OIDC_PROVIDERS_JSON` configures trusted providers:

```json
[
  {
    "id": "company",
    "name": "Company",
    "issuer": "https://identity.example/realm",
    "client_id": "registered-client",
    "client_secret_env": "COMPANY_OIDC_SECRET"
  }
]
```

The named environment variable supplies the secret privately. If the list is
empty, existing `FOUNDRY_GOOGLE_CLIENT_ID` and `FOUNDRY_GOOGLE_CLIENT_SECRET`
configure Google. Secrets never appear in the public provider list.

For a registered public client using PKCE and token endpoint authentication
method `none`, omit `client_secret_env`. Studio sends the client ID and PKCE
verifier without a client secret. A configured secret variable must exist and
contain a nonempty value; an unavailable secret fails the exchange.

Providers use discovery, authorization code flow with S256 PKCE, a browser-bound
state nonce, signed ID tokens, exact issuer/audience checks and expiry checks.
Discovery endpoints must stay on the configured issuer origin; the standard
Google endpoint origins are explicitly allowed for Google. HTTPS is required.
`FOUNDRY_FEDERATION_LOOPBACK_TEST=true` admits numeric-loopback HTTP only for an
explicitly loopback-bound HTTP test installation. It is not a cloud setting.

## Tenant provisioning

The trusted provisioner calls `POST /internal/federation/tenants` with its platform
bearer token and this JSON shape:

```json
{
  "tenant_id": "1h31c",
  "organization_id": "00000000-0000-4000-8000-000000000001",
  "origin": "https://1h31c.tryhamster.dev",
  "service_token": "privately-generated-unique-tenant-token",
  "bootstrap_provider": "google",
  "bootstrap_issuer": "https://accounts.google.com",
  "bootstrap_subject": "verified-provider-subject"
}
```

The example token is not usable; generate at least 32 bytes. Put its value only
in the tenant's Secret and the authenticated registration request. The dashboard
stores its hash. Registration creates the organization, records the exact origin
and invites the explicitly identified owner. Retrying the same tenant preserves
its organization and existing accepted/revoked grants. An organization rebind is
rejected. Updating the token rotates the tenant's service credential.

The provisioner owns the registration interface. Never expose its token to
Studio users or a sandbox, and never accept a destination or tenant identity
from an untrusted forwarded header. `bootstrap_subject` is optional for later
registrations; initial owners require an explicit invitation or the existing
standalone bootstrap configuration. Federation identities use
`(provider, issuer, subject)`, never email matching.

Before tenant teardown, call `DELETE /internal/federation/tenants/<id>` with the
same platform identity. The idempotent operation disables its service credential
and outstanding handoffs; existing tenant sessions fail their next central
check. User identities and other tenants' memberships remain intact.

## Browser and service contracts

- `GET /auth/config`: non-secret mode and configured provider names.
- `GET /auth/tenants`: authenticated, currently accessible tenant destinations.
- `GET /auth/login`: tenant mode first establishes its own browser binding;
  dashboard/standalone mode starts the selected OIDC flow.
- `GET /auth/callback`: the central registered OIDC callback.
- `GET /auth/continue?request=...`: verifies the central session and membership,
  then sends a one-use code to the registered tenant origin.
- `GET /auth/consume?request=...&code=...`: tenant exchanges the code with its
  service identity and browser binding, then issues its own host-only session.
- `/internal/federation/handoffs`, `/internal/federation/exchange`, and
  `/internal/federation/session/check`: authenticated tenant backchannel APIs.

Codes expire after 60 seconds and bind the tenant, browser nonce, central
session and user. Tenant sessions never contain Google or provider tokens.
They recheck the central session and current membership on authenticated calls;
central logout, membership revocation and tenant credential revocation therefore
fail closed. Streams use the existing `session_active` recheck. A dashboard outage
does not grant offline tenant access. Within a tenant, current local Casbin
checks remain authoritative for product resources. Provisioned federation roles
initialize new members; an existing suspended local membership is not restored
by signing in again.

Keep the backchannel endpoints behind the deployment's private service boundary,
and require their machine credentials even on private networks. Configure
`FOUNDRY_FEDERATION_DASHBOARD_API_ORIGIN` to the private HTTPS listener (for example
`https://platform-auth.platform-auth.svc.cluster.local:8443`) and mount its public
CA PEM through `FOUNDRY_FEDERATION_CA_FILE`. Certificate and hostname verification
remain enabled. Browser redirects always use `FOUNDRY_FEDERATION_DASHBOARD_ORIGIN`.
Standalone test setups may omit the API origin to use the public origin.
Log paths without query strings; callback codes and credentials are not logs.

## Verification

```sh
cargo test --manifest-path apps/studio/server/Cargo.toml auth:: --lib
cargo build --manifest-path apps/studio/server/Cargo.toml
python3 apps/studio/server/tests/federation_e2e.py \
  --binary target/debug/foundry \
  --web-dir apps/studio/web/dist \
  --browser-script apps/studio/web/tests/federation.browser.mjs
```

The integration test creates and removes a dedicated PostgreSQL cluster, three
databases and a signed local OIDC issuer. It checks provider verification, real
browser sign-in, tenant selection, cookie binding, code replay/expiry,
cross-tenant denial, equal-email identity separation and live revocation. It
never uses the smoke-login route. Real customer-provider sign-in, registered
cloud callbacks and cloud network isolation require their own live acceptance.

## Conditional registration adoption

In dashboard mode, the platform-authenticated
`GET /internal/federation/tenants/<id>` returns `schema_version: 1`, `tenant_id`,
`organization_id`, `origin`, `active`, `token_sha256`, and
`registration_sha256`. It does not return the service token. The fingerprint is
lowercase SHA-256 of compact UTF-8 JSON with sorted object keys, excluding the
fingerprint itself. Existing authentication rate limits and `no-store` headers
apply. Malformed stored evidence fails closed.

Only a genuinely missing registration returns HTTP 404 with
`error.code=registration_not_found`. Dashboard mode being disabled and an older
server lacking this route return different errors; neither authorizes creation.
An adoption client must verify the organization, exact origin, active status,
service-token hash and fingerprint. An exact existing registration requires no
POST. A mismatch must stop adoption rather than rotate or reactivate it.

For an absent registration, send the existing POST shape with
`If-None-Match: *`. The transaction inserts only; existing or concurrent tenant
registrations return HTTP 409 without updating tokens, origins, organizations,
active status or invitations. Repeat GET after success and verify the expected
evidence. Malformed or repeated precondition headers are rejected. POST without
this header retains its existing credential-rotation behavior for callers that
explicitly own that operation.
