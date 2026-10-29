# Native agent dependency security backports

These overrides retain the pinned Adam SDK API and version. They do not modify
or claim publication of the upstream SDK. `upstream-sha256.json` records the
SHA-256 of each copied upstream file before modification, with the exact source
revision or crate release. License and notice files are retained alongside each
crate. All other files in each copy are unchanged unless listed below.

## object_store 0.11.2

Source: Apache Arrow object_store 0.11.2 from its crates.io archive. The original
crate checksum in the application lock was
`3cfccb68961a56facde1163f9319e0d15743352344e7808a11795fb99698dcaf`.

- `Cargo.toml` selects quick-xml 0.42 instead of 0.37 and makes standalone tests
  independent of the containing application workspace.
- `src/client/mod.rs` rejects unsupported proxy schemes at client construction,
  preserving the original behavior with the current reqwest release.
- `src/client/retry.rs` updates only the redirect test fixture to issue eleven
  redirects. reqwest 0.12.28 changed its default limit boundary from rejecting
  the tenth to rejecting the eleventh; the test still proves loop rejection.
  Production redirect behavior remains unchanged.
- `src/lib.rs` registers `security_xml_tests.rs` only in test builds.
- `src/security_xml_tests.rs` proves valid XML decoding, rejection of excessive
  namespaces and duplicate attributes, and refusal to resolve external entities.
- `src/integration.rs` replaces oversized literal format widths with equivalent
  dynamic widths, preserving the original multipart test bytes on Rust 1.98.
- Trailing whitespace is normalized in `LICENSE.txt` and two documentation lines
  of `src/gcp/credential.rs`; their content and behavior are unchanged.

The original AWS and GCP feature sets remain enabled. Their XML parser paths are
reachable; this is a parser upgrade, not an assertion that those paths are unused.
RUSTSEC-2026-0194 and RUSTSEC-2026-0195 identify 0.41.0 as the first fixed release.
The selected 0.42.0 package is a published registry artifact and retains its real
version and checksum in the application lock.

## adam-oauth 0.1.27

Source: `gethamster/adam` commit
`8f1527e09477d4bc0e516dd4e9ce1e551705e330`, `crates/adam-oauth`.

- `Cargo.toml` expands the pinned workspace dependencies into their exact existing
  versions/source references and removes `openidconnect`.
- `src/discovery.rs` delegates only OIDC provider-metadata discovery to the new
  `src/oidc_metadata.rs`; exported functions and returned metadata remain intact.
- `src/lib.rs` registers the private metadata module.
- `src/oidc_metadata.rs` validates the configured issuer, required OIDC fields,
  endpoint URLs and fetched JWKS envelope through the existing bounded,
  DNS-pinned OAuth transport. Metadata cannot grant new trusted origins.
  Remote endpoints require HTTPS; numeric/localhost HTTP remains available for
  explicitly trusted loopback tests. Redirect and body-size policies are unchanged.

The OAuth broker only used `openidconnect` for discovery, not token verification
or signing. The replacement does not implement cryptography. It preserves the
JWKS fetch and validation of the JSON envelope while discarding the unused key
objects; it makes no claim that discovery authenticates a token. Actual token
verification remains with the appropriate authentication owner.

Regression tests include successful discovery, exact issuer mismatch, required
field and malformed JWKS rejection, HTTPS rules and metadata-origin isolation.
Existing OAuth transport, callback, PKCE, vault and discovery tests must pass.

## Remaining lock-only RSA entry

The application does not select MySQL. Cargo nevertheless retains the optional
SQLx MySQL dependency and its rsa package in Cargo.lock. This override removes
the previously active openidconnect dependency, but does not falsify Cargo.lock,
suppress the advisory, or claim a clean lock-only cargo-audit result.

`audit.json` preserves raw cargo-audit output. `active-dependencies.json` records
Cargo-tree selection from this application's actual normal/build/dev graph for
both `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, bound to the
manifest and lockfile SHA-256. Cargo metadata also contains optional SQLx edges
that are not compiled; the record preserves those separately rather than
mistaking their transitive closure for a build graph. A test rejects any future
selected RSA dependency. Independent security review classified the remaining
RSA advisory as not applicable to these selected hosted build units; it is not
a globally remediated dependency. MySQL must not be enabled without a new review.

## Validation

Validated locally on 2026-10-28: object_store 129 passing tests (3 existing
ignored), adam-oauth 169 passing tests, native agent 80 passing tests (3 existing
ignored), and all-target native Clippy with warnings denied. Package and graph
checks passed (17 tests, 1 pre-existing skipped test). The graph guard also runs
in the native check script and CI. These checks do not substitute for live
OpenShell/Kata qualification or provider sign-in. Raw cargo audit still exits 1
for the uncompiled optional RSA entry and retains its other warnings.

## Reproduction

```sh
cargo test --manifest-path apps/agent/vendor/adam-oauth/Cargo.toml --lib
cargo test --manifest-path apps/agent/vendor/object_store/Cargo.toml --features aws,gcp --lib
cargo test --manifest-path apps/agent/Cargo.toml --locked --lib
cargo tree --manifest-path apps/agent/Cargo.toml --locked --target x86_64-unknown-linux-gnu --edges normal,build,dev --invert rsa
cargo audit --file apps/agent/Cargo.lock
```

The native package source snapshot includes vendor sources, licenses and these
records. Standalone dependency test lockfiles and external build caches are not
release inputs. Remove these overrides when a qualified upstream release supplies
the same fixes, and re-run the native and package qualification gates.

## adam-model 0.1.27 workload-federation hook

Source: `gethamster/adam` commit
`8f1527e09477d4bc0e516dd4e9ce1e551705e330`, `crates/adam-model`.
The copied source and tests retain their upstream hashes in
`upstream-sha256.json`; Apache-2.0 license and notice are preserved.

- `Cargo.toml` expands workspace dependencies to the original versions and exact
  pinned Git source, with a standalone workspace for review and tests.
- `model_auth/host_source.rs` provides an additive host credential factory. When
  absent, ordinary SDK authentication remains unchanged.
- `resolve.rs` consults the host factory for direct OpenAI and Anthropic models
  before static keys or development-gateway selection. Host-owned credentials
  reject caller-selected API URLs and key variables instead of falling back.
- `providers/anthropic.rs` uses Bearer authorization for OAuth/OIDC credentials;
  API-key credentials retain `x-api-key` behavior.
- `tests/host_federation.rs` verifies factory precedence, target confinement and
  actual Anthropic HTTP Bearer headers.

The System adapter obtains an immutable, provisioner-assigned connection for its
runtime tenant. It does not implement consumer ChatGPT/Claude subscription login.

### Descriptor-bound native Vertex models

The existing vendored `resolve.rs` additionally exposes
`install_host_model_factory`. An installed factory receives the complete native
model descriptor before any environment or gateway credential lookup. Bare model
IDs are denied while this factory is installed. Without a factory, the resolver
and its OpenAI/Anthropic credential hook retain their existing behavior.

System validates its exact Vertex provider, model and API and refuses a
model-supplied endpoint. It constructs the public `GoogleModel` at the official
Google endpoint derived from the operator's project/location settings, with a
per-request `ModelAuth::Source` for its named attached GCE service account.
`providers/google.rs` adds an optional host-owned HTTP client. Native Vertex uses
it to disable ambient proxies and redirects for inference; ordinary SDK clients
retain their existing transport. A real native metadata-plus-inference HTTP test
runs under proxy environment settings and proves redirect rejection.
The normal model wrapper still applies after resolution, preserving native authorization and
budget admission. `tests/host_model_factory.rs` verifies descriptor confinement,
absence of ambient credential fallback, and wrapper application in an isolated
test process. These are local changes; original upstream hashes remain unchanged.
