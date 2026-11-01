# Release tracks

`distribution/tracks.json` is the versioned source of truth for the whole
installation. It contains `general-release`, `early-release`, and
`developer-preview`. General release is the default. Track selection belongs
to the installation; all of its users share the same software and boolean
feature defaults. There are no component or per-user flag overrides in this
contract.

Each entry binds component versions, source commits, immutable artifact URIs,
digests, sizes, and supported deployment targets. Target-specific metadata is
checked against those pins. A missing target holds installation or update;
another platform's artifacts are never substituted. Dependencies required by
only one target are listed in that target's component set.

The SHA-256 of an entry's compact, recursively key-sorted JSON is its
`manifest_digest`. Another track's update does not change that digest. An entry
generation prevents replay within the track; it does not authorize a software
or database downgrade. Selecting an older track retains the installed version
until a compatible forward selection is available.

## Installation and status

Use `system update --track general-release`, `early-release`, or
`developer-preview` to select a track. Studio Updates exposes the same choices.
Native, Docker, and cloud adapters retain their existing service, state, and
credential ownership. Their background reconciliation does not require an
open Studio browser. Explicit manual, nightly, and paused policies survive
migration. Existing component pins hold track adoption until explicitly
migrated.

`system tracks validate distribution/tracks.json` checks the source contract.
`system tracks resolve distribution/tracks.json general-release TARGET` shows
the exact entry and digest without installing anything. Runtime reports
distinguish the requested track from the installed track and include the
installed digest and component versions.

The updater verifies the signed public `tracks.json` asset, then verifies the
selected immutable target metadata and artifacts. The existing signing key
and exact-payload verification remain in use. Published source alone is not a
substitute for artifact verification. During the reader-first bridge rollout,
an installation without an explicit track can still read its existing release
source if the new signed manifest has not been published. Explicit track
selection never silently falls back.

## Feature defaults

Flags are namespaced boolean values in the selected entry. Runtime consumers
recognize an explicit set of supported keys; unknown flags remain disabled.
Studio reads the installed snapshot for each request and returns permitted
effective values to authenticated clients. The initial `studio.release-details`
flag controls optional read-only release diagnostics. Basic update status is
always available.

Container controllers project the installed snapshot through
`SYSTEM_RELEASE_SNAPSHOT_FILE`; native installations use the updater status
inbox. The snapshot contains the installed track, release ID, digest, component
versions, artifact digests, target, and feature values. A flag-only update
refreshes this snapshot without rebuilding components or restarting services
that support live configuration reads.

## Publication and promotion

The Release tracks workflow runs trusted `main` code. A component publisher
submits a signed event naming its previous component digest, immutable new
release, and regenerated target metadata. The workflow verifies the event and
proposes only the developer-preview update through a protected pull request.
Duplicate events reuse the current selection; stale conflicting events fail.
Unchanged component artifacts are retained.

Verified native candidate publication emits these events automatically through
the SRE publisher. Its bounded `channels/component-events.json` outbox points
to immutable signed event objects; the System workflow consumes it with
read-only artifact access. Missing source-ancestry evidence or incomplete
target coverage holds integration without discarding the published candidate.
The source checkout can be inferred from an in-checkout artifact directory or
supplied through the trusted publisher's `SYSTEM_COMPONENT_SOURCE_REPO` setting.

The SRE `publish-tracks.py` tool signs only the accepted System manifest or an
exact derived qualification snapshot. Its `cycle` command retains the snapshot,
canary assignments, observation history, and publication receipts in the
existing GCS control store. It proposes early release after five minutes of
continuous healthy observations and general release after thirty minutes.
Canaries run the destination's actual flag configuration. Browser receipts are
written through the authenticated controller and bound to the installed
candidate, target, and instance. Stale or failed evidence holds promotion.

Configure the workflow's existing-identity access through repository variables
`SYSTEM_RELEASE_WORKLOAD_IDENTITY_PROVIDER` and
`SYSTEM_RELEASE_SERVICE_ACCOUNT`. `SYSTEM_RELEASE_CANARIES` is the explicitly
enrolled target-to-environment mapping for each destination track. Keep
credentials out of the manifest and repository variables. Repository checks
and release authorization remain required; workflow dispatch alone cannot
authorize an unsigned artifact or bypass protected source integration.

After verified publication, the workflow exposes the signed manifest in the
public System release. Source and artifact publication requires the owning
repository and referenced artifact targets to be publicly readable. Existing
private artifacts require an explicit verified publication step before a
public installation can adopt them.
