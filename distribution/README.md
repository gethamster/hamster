# System distribution

The Rust build assembles module-owned deployment inputs using `assembly.v1.json` (System services) and `assembly.studio-candidate.v1.json` (Studio workspace dependencies). `system resources export DIRECTORY` exports both Compose profiles, the complete System Helm chart, example project sources, and installation helpers from embedded resources. Module sources are canonical; exported files are generated release resources.

`release.json` selects the private distribution version independently of upstream versions and preserved executable identities. `catalogs` retains installed project bindings and operation identities. Installation examples remain declarative and use immutable image digests.

After review and a clean merged commit, build and verify the native agent with `apps/agent/scripts/package.sh`. Run `python3 scripts/package-distribution.py --help` for assembly inputs. The package command binds the merged commit/tree, qualified native deployment identity, changed image archives, Studio executable/assets/migrations, upstream image/source identities, and asset checksums. Publish the resulting assets explicitly to the private `gethamster/system` release; this does not trigger deployment or promotion.

Qualify the same resources and artifacts in isolation before updating Foundry, then Local. Keep configuration, secrets, runtime locks, database backups, and transcripts outside the source and release resources. Releases remains the authority for product preview and promotion.
