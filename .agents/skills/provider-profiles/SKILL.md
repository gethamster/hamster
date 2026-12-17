---
name: provider-profiles
description: >-
  Use when a sandbox workload needs a credential: member coding subscriptions,
  installation model keys, or any new third-party token. Explains OpenShell
  provider profiles, how System creates providers through sandbox access, and
  when a credential belongs in a profile versus somewhere else.
metadata:
  audience: "contributors"
---

# Provider profiles

A **provider profile** is OpenShell's definition of one kind of credential. It
lives in the gateway and says three things: what the secret is called, which host
it may be injected into, and which binary may use it. A **provider** is one
stored instance of a profile (a member's token, an installation key), and a
sandbox only ever sees a placeholder: the gateway swaps in the real secret on the
way out, and only for the profile's endpoints and binaries.

## Worked example: the member Claude subscription

`apps/studio/server/examples/thread-minion/claude-subscription.profile.yaml` says:

- the secret is `CLAUDE_CODE_OAUTH_TOKEN`, the token a member gets from
  `claude setup-token`;
- it goes only to `api.anthropic.com:443`, as a bearer `authorization` header;
- only `/usr/local/bin/claude` may use it.

When a member saves their Claude subscription, Studio asks sandbox access to
create a provider named `claude-sub-<id>` of type `claude-subscription`. The
gateway can only create it if that profile is already imported into the tenant's
workspace (profiles are workspace-scoped, so the provider names that workspace as
its `profile_workspace`). Access forwards the write with the policy principal
after Studio authorizes it for that member. When the member starts a thread, the
owner attaches the provider at creation; the gateway then injects the real token
into requests to Anthropic, so the sandbox only ever sees a placeholder.

## Other profiles in use

- **`google-vertex-ai`** (`google-vertex-ai.profile.yaml`): an installation
  credential. The gateway holds refresh material (gcloud ADC or a service-account
  key) and mints short-lived tokens itself; only the access token is injected, as
  a bearer header to the `aiplatform` hosts, for `/usr/local/bin/system-agent`.
  The operator creates the provider and lists it in sandbox access's
  `owner_installation_providers` so the owner may attach it. Hosted installs use
  it; cargo dev does not (it calls Bedrock or OpenRouter through the model broker).
- **`anthropic`** (`anthropic.profile.yaml`): an installation API key, injected
  as an `x-api-key` header to `api.anthropic.com`. Same installation pattern.
- **Codex is the counter-example.** Codex refreshes its own ChatGPT tokens and
  rotates the refresh token, and refresh responses return to the guest. A
  placeholder cannot survive that, so Codex sign-ins are delivered into the
  sandbox once by the owner instead of being a provider.

## Where to rely on profiles

Use a profile when the secret is presented as a header (or query parameter) to a
fixed set of hosts by a known binary, and the gateway can hold it (or refresh it)
on its own. That covers API keys, static bearer tokens and gateway-refreshable
OAuth. Then:

1. Author the profile next to its consumer (today `apps/studio/server/examples/thread-minion/`),
   naming the image's exact binary paths and the minimal endpoints, `protocol: rest`
   and `enforcement: enforce`.
2. Make the environment policy (`thread-minion/policy.yaml` or
   `team-workspace/policy.yaml`) allow the same endpoints for the same binary with
   L7 inspection; injection needs TLS termination, so never `tls: skip` there.
3. Import the profile into each tenant workspace. Sandbox access enrollment
   imports `github-user` and `github-installation` itself, on every gateway, only
   when missing (`packages/sandbox-access/src/fixed_profiles.rs`, which compiles in
   the example files; extending the set means editing its `FILES` and lowering).
   Every other profile is an operator step (cargo dev's `gateway::ensure_profiles`;
   SRE in hosted installations). Updating a stored profile is always an operator
   step: enrollment never overwrites one.
4. Decide who writes providers: member credentials go through Studio and sandbox
   access (extend the narrow provider rule in `packages/sandbox-access/src/policy.rs`
   and Studio's `authorize_credential`); installation credentials are created by
   the operator and allow-listed in `owner_installation_providers`.

Do not use a profile for credentials the guest must read or rotate itself (Codex),
for anything that would need a new auth mechanism, or to hand a guest a real
secret "temporarily". Never put a real credential in a sandbox environment
variable, image, upload or policy.
