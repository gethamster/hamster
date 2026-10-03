# Foundations

Foundations owns common installation infrastructure: WALGIT, object storage, registry, and shared PostgreSQL/Redis servers where configured. Dedicated observability databases belong to Signals. Foundations provides shared services; consumers own their logical databases, migrations, credentials, and API permissions.

## Sources and configuration

`compose/services.json` owns `walgit`, `rustfs`, `registry`, `create-bucket`, and `init-data`. `helm/` owns WALGIT deployment and private network policy. `infra/gcp/` holds common infrastructure provisioning and native builder inputs. Installation catalogs and complete generated bundles live under `../distribution`.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`compose/studio-postgres.yaml` retains Studio's standalone PostgreSQL test/development profile.

## APIs and state

WALGIT, the registry, and object storage retain their existing upstream protocols, service names, volume names, and installation scopes. System does not use shared infrastructure ownership to take ownership of downstream application records. Database schemas and signing protocols are unchanged.

Foundations supports every composition module. Infrastructure configuration is declarative; every deployable image is pinned by digest. Never commit credentials, Kubernetes Secrets, Terraform state, tfvars, local image locks, runtime databases, or transcripts. Google Cloud inspection and changes use only CLI commands with an explicit project and exact Kubernetes context.

## Verification

The root `../scripts/check.sh` checks provisioning syntax and integrated storage/registry regressions. Baseline comparison includes foundations-only startup. Production installation remains gated by `../docs/readiness.md`; local cutover requires consistent backups and preservation of each consumer's data.
