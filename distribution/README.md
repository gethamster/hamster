# System distribution

The Rust build assembles module-owned deployment inputs using `assembly.v1.json` (System services) and `assembly.studio-candidate.v1.json` (Studio workspace dependencies). `system resources export DIRECTORY` exports both Compose profiles, the complete System Helm chart, example project sources, and installation helpers from embedded resources. Module sources are canonical; exported files are generated release resources.

`release.json` selects the private distribution version independently of upstream versions and preserved executable identities. `catalogs` retains installed project bindings and operation identities. Installation examples remain declarative and use immutable image digests.

Both release recipes select compiled inputs explicitly, including GitHub authority, the Studio update wire module, sandbox policies, and the Studio launcher. Unrelated source changes retain the selected-input fingerprint and can reuse the latest build.

Retained Linux native transitions stop affected selected and retired services in reverse persisted installed-catalog order, including on journal replay. Selected services then start in forward destination-catalog order. Retired services outside the installed order must already be stopped before their remaining owned definitions can be removed.

Resume records an operation-owned `updates/resume-pending.json` before it removes the quiescence fence. Matching retries restore the verified current selection even while updates are paused. They clear the intent only after health checks and durable acknowledgement. Pending intent alone does not block existing explicit application-journal recovery. If both a quiescence fence and an unfinished application journal remain, automatic resume stays blocked.

After review and a clean merged commit, build and verify the native agent with `apps/agent/scripts/package.sh`. Run `python3 scripts/package-distribution.py --help` for assembly inputs. The package command binds the merged commit/tree, qualified native deployment identity, changed image archives, Studio executable/assets/migrations, upstream image/source identities, and asset checksums. Publish the resulting assets explicitly to the private `gethamster/system` release; this does not trigger deployment or promotion.

Qualify the same resources and artifacts in isolation before updating Studio, then Local. Keep configuration, secrets, runtime locks, database backups, and transcripts outside the source and release resources. Releases remains the authority for product preview and promotion.

During the P384 release-signature rollover, the public installer substitutes a fixed signature-capable bootstrap CLI only for the two exact historical Linux AMD64 and Mac ARM64 helper archive digests that cannot read the new catalog. The replacement archive size and SHA256 are pinned in the installer; the requested track still selects all installed services. Other helper archives retain their signed track selection.
