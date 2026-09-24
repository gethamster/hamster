# Readiness and release gates

The Kubernetes install is only one layer of readiness. The stack is not ready
for public use until every gate below is demonstrated on the pinned images.

## Current blockers

- Adam's Runs API is being packaged, but the full conversational Adam host does
  not yet have a production image, a fixed port/health contract, or verified
  OIDC invite enforcement. Set `full_conversation_host_ready` only after that
  host passes its authorization tests. The installer rejects it by default.
- Real product and AX OCI digests must be published before `images.lock.json`
  can be completed. The example lock intentionally contains no deployable image.
- Bundled WALGIT needs a published image digest, OIDC config and Secrets, GCS
  bucket, Workload Identity grants, and a restore test. ClickStack/ClickHouse
  still needs a separately installed private Service and operators with pinned
  images and restore-tested storage. The installer verifies its Service type,
  ready endpoints, and pod image, not application health.
- Horde's production HTTP/network listener and health endpoint must be defined
  for this chart. Do not fill in a guessed port. A TCP probe alone proves only
  that a socket opened.
- Existing Secrets must provide the Adam Runs OIDC and project grant settings,
  the private Horde bridge tokens, and the shared acceptance/checkpoint HMAC
  keys. Adam Runs must also hold the matching Releases API token once its
  preview and promotion client is wired. The installer checks matching values
  without recording them; Signals never receives this token.
- The existing AX GKE proof must be connected to the chart's Horde controller
  and pass the [AX canary](ax.md). GCP deploy credentials, public DNS/TLS, and
  tenant-owned Cloud Run targets must be supplied by their owners.
- The Horde control port admits only the configured AX WorkerPool and
  Substrate egress pods. Other runtime peers need an explicit reviewed network
  policy change and private routing; they are not implicitly admitted.

## Whole-system acceptance

Run the same contract suite against an external Git remote and WALGIT. A Run
must keep one branch through multiple feedback rounds and authorized fast-forward
pushes. Preview must show the exact verified commit and OCI digest. A preview
failure must preserve the branch and feedback. Release must hold if the Run or
`main` head changes, retry idempotently after an unknown response, and deploy the
reviewed digest. The accepted release closes the Run.

The first public preview must use a per-Run hostname routed through Adam to a
private Cloud Run service. It needs project-scoped OIDC authorization, a Cloud
Run identity token on the upstream request, TLS, and cookie/redirect isolation
between Runs. Static assets, POST requests, and WebSockets must work. Adam Runs
currently records a preview URL but does not implement this reverse proxy, so
no preview should be presented as a working public deployment yet.

Exercise two tenants sharing provider accounts, including grants, budgets,
worker loss, uncertain reservations, and disk pressure. Confirm Signals can
create a finding linked to a Thread and trigger routine work only under policy.
Check backup restoration into a separate cluster before relying on a snapshot.

AWS is gated on a separate EKS proof for AX, nested Docker, object storage,
cache pressure, and isolation. No VM fallback or cross-cloud live replication is
part of this version.
