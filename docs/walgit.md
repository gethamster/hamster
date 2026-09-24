# Bundled WALGIT

The GCP chart can install WALGIT as a private source service. Build its OCI
image from the exact upstream commit recorded in `images.lock.json`, publish it
to the selected registry, and record the resulting digest. The upstream
`Containerfile` runs as UID 1000, listens on port 8080, and checks `/readyz`.

On a new cluster, OpenTofu creates a versioned GCS bucket and a GCP service
account for the `hamster-system/walgit` Kubernetes ServiceAccount. It grants
that identity object access only to the WALGIT bucket. On the existing
`horde-fleet/horde-workers` cluster, provide an equivalent bucket, identity,
and Workload Identity binding before `system install`. Do not use node-wide
storage credentials.

Create an existing Kubernetes Secret whose `walgit.toml` config binds
`0.0.0.0:8080`, uses `store.backend = "gcs"` with the configured bucket, and
enforces OIDC with `anonymous_read = false` and an invite allowlist. Set
`cache.dir = "/var/lib/walgit"`, `cache.mode = "budget"`, and a `max_bytes`
at most 80% of the configured PVC size. Put the OIDC session secret in a
separate environment Secret as `WALGIT__SERVER__AUTH__SESSION_SECRET` with at
least 32 bytes. Keep both Secrets outside Git. Preflight reads their key names
and validates these settings without printing values.

The chart retains the local cache PVC, but the GCS bucket is authoritative for
Git data. Its versioning protects against accidental object replacement; a
restore test must still recreate WALGIT in a separate namespace from a bucket
snapshot or copy and verify clone, branch, push, and policy behavior. The
private ClusterIP Service and ingress policy admit only Adam, Horde, Releases,
and the intended AX/Substrate runtime peers. They do not expose Git to a laptop
or the tailnet. Add a reviewed authenticated network path for human pushes
before declaring WALGIT a usable source for remote users.

The pinned upstream WALGIT implements per-repository `protect` policies in
receive-pack. A missing policy allows any writer to move any ref. Before a
project uses native promotion, set and read back its repo policy through the
WALGIT policy API or CLI: prohibit `force-push` and `delete` on Run branches,
and restrict `main` `create`, `update`, and `delete` to the Releases principal
and a documented recovery identity. Do not restrict every `main` update if
Releases must advance it directly. Confirm that the OIDC principal seen by
WALGIT matches the policy's principal or group membership. Canary with an
authorized fast-forward Run push, a rejected Run rewind, a rejected direct
human `main` update, and an accepted Releases fast-forward `main` update.
Recheck on every new repository and policy change. This chart does not create
per-repo policies or prove principal mapping, so WALGIT promotion is held until
that canary passes. WALGIT's `history` and `size` policy effects are specified
but not enforced at the pinned revision; do not rely on them for this gate.
