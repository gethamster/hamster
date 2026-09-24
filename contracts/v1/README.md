# Branch-based Run contract, version 1

These JSON Schemas define the identities exchanged by Adam, Horde, Releases, and Signals. A Run owns one mutable Git branch. A checkpoint identifies an immutable commit on that branch; a preview identifies the exact commit and OCI image it serves. Feedback stays attached to its target commit even after the branch moves.

Use full branch refs such as `refs/heads/horde/<run_id>`, lowercase full Git object IDs, and OCI digests ending in `@sha256:<64 lowercase hex digits>`. Services must reject an unknown schema version instead of silently interpreting it as version 1.

The event envelope is delivery-at-least-once. Consumers deduplicate by `event_id`; producers preserve the same `event_id` and payload when retrying. `idempotency_key` identifies the originating operation and may appear in several distinct events. IDs are opaque strings, scoped by `tenant_id` and `project_id`; clients must not infer authority from their shape.

Run `uv run --with jsonschema python contracts/check.py` from the system repository to validate the schemas and representative valid and invalid messages.

Only the service that owns a fact can emit it. Horde owns Run heads and validated checkpoints. Adam owns human feedback. The trusted builder owns the commit-to-image attestation and preview identity. Releases owns promotion and deployment records. Signals owns telemetry findings. A release must verify validation and build attestations before advancing `main`; these schemas alone do not authorize a release.
