# Managed recipes

`assembly.json` uses the controller's frozen `artifact_inputs` to prepare native
payloads for System assembly. It invokes `scripts/managed-assembly.py`; no Rust,
Go, or application toolchain is installed by this recipe. The native macOS worker
uses `NATIVE_RECIPE=.dagger/assembly-native.json` with the same script.

Set `ASSEMBLY_SPEC` to a JSON object containing `platform`, `system_commit`, and
`components`. Each component maps to an `input` name from the controller's
`artifact_inputs`, an `artifact` filename in that input, and its `source_commit`.
Zitadel also requires `identity_version`. For Agent or Zitadel, the controller's
`source.bundle` and `source-identity` must contain the selected System commit as
an ancestor of the accepted source. Assembly checks out that frozen revision to
supply its owning package verifier or runtime helpers. CLI evidence includes its
original archive through a relative path, so later jobs can reuse it after transfer.

The output contains `native-components.tar.gz` and `assembly-inputs.json` with
the measured component payloads and provenance. Full catalog assembly, signing,
and track qualification follow this step and use these retained outputs.
Publication credentials are not inputs to this recipe.

`native-catalog.json` composes the prepared Mac payloads with the unchanged
dependencies from a signed native baseline. Its `components` artifact input
selects the preceding assembly's `native-components.tar.gz` and
`assembly-inputs.json`. `CATALOG_SPEC` contains the baseline's immutable R2
`uri`, `sha256`, and `bytes`, plus the new `release_id` and `version`. The recipe
verifies the baseline signature and every reused archive before preserving the
complete service catalog. Its source inputs include `source.bundle` for System
and `releases.bundle`, `signals.bundle`, and `zitadel.bundle` for the selected
component revisions. The native worker uses `.dagger/native-catalog-worker.json`.
The output remains unqualified and unsigned until the existing release-track
qualification and publication steps complete.

The same `native-catalog.json` recipe accepts `linux/amd64` component inputs. It
uses `scripts/managed-linux-catalog.py` and the existing native host assembler,
preserving the signed baseline's complete catalog. This variant also requires a
controller-verified `sre.bundle` source input with the existing `scripts/native_release.py`
signature and native-image validator, plus the nonsecret `SYSTEM_PROJECT_ID` and
`SYSTEM_ARTIFACT_BUCKET` build variables required by that validator. The pinned Linux assembly environment resolves runtime shared
libraries without modifying the retained executables. Library hashes are included
in component provenance. No compiler runs during this assembly step.
