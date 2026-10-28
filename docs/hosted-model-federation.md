# Hosted model API federation

The trusted native System can exchange its attached Google workload identity for
short-lived OpenAI or Claude API credentials. Provider access tokens stay in
memory, are used only in request headers, and are never written into a sandbox,
application state, logs, build arguments, or a credential file.

This integration supports **API accounts** owned by the platform or by a tenant.
It does not implement consumer subscription token sharing. Hosted Sign in with
ChatGPT requires OpenAI's applicable partner/client registration. Claude consumer
subscription credentials cannot be collected or routed through this custom
agent. Customer dashboard connection setup is a separate authorization workflow;
this runtime accepts only provisioner-installed, tenant-bound connection records.

## Runtime configuration

Set `SYSTEM_AGENT_MODEL_FEDERATION_JSON` to a JSON array with one or two records,
with at most one record for each provider. `SYSTEM_AGENT_OPENSHELL_WORKSPACE`
identifies the trusted runtime tenant; every record's `tenant` must match it.
A tenant-owned record additionally has `owner={"kind":"tenant","tenant":"ID"}`;
a platform-funded record has `owner={"kind":"platform"}`. The owner field records
billing responsibility and never grants a caller permission to select a record.

Each record contains:

- `tenant`, `owner`, `google_subject` (the immutable numeric service-account ID),
  and `google_email` (the attached Google service-account email).
- For OpenAI, `provider={"kind":"openai","identity_provider_id":"...",
  "service_account_id":"..."}`.
- For Claude, `provider={"kind":"anthropic","organization_id":"UUID",
  "federation_rule_id":"fdrl_...","service_account_id":"svac_...",
  "workspace_id":"wrkspc_..."}`. The explicit workspace is required; `default`
  and all-workspace selection are unsupported.

These values are provider resource IDs, not keys or bearer credentials. Store the
record in trusted installation configuration. Do not accept these fields from a
conversation, model request, tenant URL, or browser without an independently
verified administrator connection workflow. Moving a connection requires a new
reviewed host configuration, not retargeting a cached token.

Present but malformed configuration fails startup. The selected API model must
have an assigned connection. Once federation is configured, unassigned model
providers are denied: static keys, local development brokers and AI gateway
credentials do not provide a fallback. Host-owned connections also reject
caller-selected API base URLs and key variables. With the setting absent,
existing standalone installation authentication remains unchanged.

The native packaging CLI now accepts `--model-provider anthropic` as well as
OpenAI. Its default Claude model is `claude-sonnet-5`; the exact selected model and
provider remain frozen in the package identity. This does not permit silently
changing an already compiled package's model configuration.

## Google identity and network boundary

Use a dedicated model-only Google service account. It needs no GCP project role,
static service-account key, Secret Manager grant or Kubernetes API role. Bind only
the intended `native-agent` Kubernetes service account using Workload Identity and
its exact namespace. Add the corresponding GSA annotation to that KSA. Do not
bind a sandbox guest, wildcard namespace, node identity or customer-controlled KSA.

The runtime obtains a fresh ID token from the GKE metadata identity endpoint with
`Metadata-Flavor: Google` and `format=full`. It locally pins issuer, audience,
service-account numeric subject, email, issue time and expiry. Provider token
exchange performs signature/JWKS verification; local claim inspection does not
replace that verification.

For the platform's GKE Dataplane V2 clusters, allow metadata traffic only from the
trusted native-agent Pod using the documented metadata destination/port, and keep
guest metadata egress denied. Keep DNS and provider HTTPS egress narrowly scoped.
The configured Google account must match the account actually attached through
Workload Identity; a default node service account is not an acceptable substitute.

## Provider configuration and minimum permissions

For OpenAI, configure Google issuer `https://accounts.google.com` and audience
`https://api.openai.com/v1`. Map the exact numeric Google subject to a dedicated
OpenAI API project service account. Restrict the mapping to model read/request
permissions. The client requires a returned `api.model.request` scope and accepts
only `api.model.read` plus `api.model.request`.

For Claude, reuse a verified Google issuer if one exists, preserving unrelated
rules. Create a separate rule matching the exact Google numeric `sub`, `email`
and audience `https://api.anthropic.com`. Target a dedicated Claude service account
and explicit workspace, with `workspace:inference` and a 600-second lifetime.
The client rejects administrative/developer scope and lifetimes above 600 seconds.

Customer-owned API connections should use a tenant-specific Google identity and
provider-side service-account/workspace mapping. Platform-funded connections
should have separately recorded platform ownership and spending controls. Never
let a tenant choose another customer's provider account or fall back to a platform
connection after a customer connection is revoked or fails.

## Renewal and failure behavior

The credential source exchanges before the cached token's earliest allowed
expiry, with a 30-second safety margin. It accounts for absolute OpenAI expiry,
issuer expiry and delivery time. Refresh is single-flight; each call has a
10-second overall deadline covering lock wait, identity retrieval and exchange.
Cancellation interrupts both refresh and waiting callers.

A provider 401 may cause one explicit refresh/retry through Adam's existing
transport. A late rejection of an older token does not invalidate a newer token.
Failed refresh discards a rejected/expired credential instead of returning it.
Responses and identity JWTs have hard size bounds. HTTP redirects and process
proxy settings are disabled for credential exchange. Remote error bodies are not
included in errors. Tokens are zeroized on owned-buffer drop where applicable;
no implementation can promise all allocator or HTTP-library copies are erased.

## Integration and validation

The pinned Adam 0.1.27 backport adds an exclusive host credential-source factory;
the SDK revision is unchanged. It runs before static/development/gateway auth,
retains System's model budget wrapper, and uses Bearer authorization for Claude
OIDC credentials while retaining `x-api-key` for ordinary API-key installations.
See `apps/agent/vendor/PATCHES.md` for exact provenance and changed files.

Run:

```sh
cargo test --manifest-path apps/agent/extensions/model-federation/Cargo.toml
cargo llvm-cov --manifest-path apps/agent/extensions/model-federation/Cargo.toml --fail-under-lines 80
cargo test --manifest-path apps/agent/vendor/adam-model/Cargo.toml --test host_federation
cargo test --manifest-path apps/agent/Cargo.toml --locked
python3 apps/agent/scripts/native_package_test.py
```

Local HTTP fixtures prove exact exchange bodies, tenant isolation, pinned claims,
expiry, concurrent refresh, rejection races, cancellation, deadline and redirect
behavior. Provider-side rule creation, actual metadata identity, model listing,
paid inference, revocation and deployed-host acceptance remain separate live gates.
This library does not establish customer dashboard connection authorization.

Official contracts:

- [OpenAI workload identity](https://developers.openai.com/api/docs/guides/workload-identity-federation)
- [OpenAI exchange reference](https://developers.openai.com/api/reference/workload-identity-federation)
- [Claude Google federation](https://platform.claude.com/docs/en/manage-claude/wif-providers/gcp)
- [Claude exchange and permission reference](https://platform.claude.com/docs/en/manage-claude/wif-reference)
