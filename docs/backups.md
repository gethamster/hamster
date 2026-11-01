# State preservation and recovery

Studio's PostgreSQL data, native Adam sessions, System installation receipts,
OpenShell workspace state, WALGIT objects, Releases records, and Signals data
have different owners. Back up each through its supported consistent mechanism
and retain the matching application, schema, configuration, and artifact identity.
A filesystem copy or volume snapshot is not a cross-service transaction.

Quiesce the affected writers when required by their storage engines. Preserve
credentials privately with the installation's recovery material. Restore into
an isolated environment first; never attach two live writers to one database or
reuse a restored runtime identity alongside its original owner.

Recovery must reconcile external Git heads, pending operations, accepted proofs,
release deployments, and original session ownership before admitting new work.
A healthy restored process does not establish those invariants. Verify actual
sign-in, authorized data reads, retained conversation recovery, and the affected
user journey. Record the recovery point and checks; do not claim an untested
recovery objective.

## Retained cluster snapshot interface

`system cluster snapshot --stack /private/stack.json` renders the existing GKE
CSI snapshot request. `--apply --confirm-context CONTEXT` applies it only to the
explicit target. Inspect the rendered PVCs and exact cluster context first.
The retained component catalog can include old Adam Runs and Horde storage;
these are not the native System/OpenShell topology.

CSI disk snapshots are crash-consistent, not a complete service backup. They do
not include external object buckets, independent OpenShell state, or other
services merely because those services share a cluster. Restore each with its
matching recorded artifact and validate its own recovery. Preserve WALGIT's
versioned object bucket; its bounded local cache is not the source of truth.
