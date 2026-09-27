# System repository

This repository composes Discovery (Adam), Delivery (Horde), Releases, and
Signals. Use the module names for product responsibilities; retain existing
repository and runtime identifiers unless a migration explicitly changes them. Product code and
authoritative product data stay in their own repositories. Keep installation
configuration declarative and pin every deployable image by digest. Do not add a
GitHub-triggered promotion path; Releases promotes verified commits and image
digests through its own API.

Never commit credentials, Kubernetes Secrets, local image locks, tfvars, state,
SQLite databases, or worker transcripts. Use only the Google Cloud CLI for GCP
inspection and changes. Always pass an explicit GCP project and exact kube
context; never use the default project. If CLI auth expires, ask Andrew to run
`gcloud auth login` himself, and continue local work.

Run `./scripts/check.sh` before a PR. Keep public ingress limited to the full
OIDC-protected Adam host. Keep Horde, the bridge, Releases, Signals, AX,
ClickStack, and WALGIT private. Do not treat a green Helm rollout as a live
tenant canary. Production install remains blocked
until the gates in `docs/readiness.md` pass.
