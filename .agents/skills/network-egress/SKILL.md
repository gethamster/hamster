---
name: network-egress
description: >-
  Use whenever a System change makes something reach a host it did not reach
  before: a new API, model or provider endpoint; a package registry, toolchain
  or asset download in a thread or workspace sandbox; or a download, base image
  or registry used while building an image or running a Dagger recipe. Sandboxes
  and build sandboxes only reach allowlisted hosts, so each new host needs a
  matching egress change in oss-sre for every deployment model, or it fails
  with a proxy 403 or a timeout.
metadata:
  audience: "contributors"
---

# Network egress

oss-sre is private. Outside contributors name the new host and why in their pull request.

Sandboxes and build sandboxes have no general internet access. Each host they may
reach is listed in oss-sre or in System's own sandbox policies, and the lists ship
with releases: hosted tenants get System's thread and workspace policies through
the `delivery-thread-policies` track record, and the policies in oss-sre
`platform-apps` are only the floor for a track without one. A System change that
starts calling a new host is incomplete until that host is admitted everywhere the
call runs. Otherwise it works on your machine and fails in production. Typical
failures:

- `curl: (22) ... 403`, `exit code: 22`, or `failed to content hash dockerfile copy`
  in a Releases or Dagger build log.
- A thread that "cannot reach" a registry or provider.
- A tool that hangs, then times out, inside a sandbox.

## When this applies

Check your diff for any new outbound destination, at runtime or build time.

Runtime (a sandbox, thread, workspace, agent or Studio service makes the call):

- A new model, provider, API or webhook endpoint.
- A new package registry or mirror, or a language toolchain download.
- A script, MCP tool or harness that fetches from a new host.

Build time (an image build or Dagger recipe makes the call):

- New `curl`, `wget`, `ADD <url>`, `pip`, `npm`, `go install` or `cargo install`
  sources in a `Dockerfile`, `.dagger/` recipe or `sandboxes/` image.
- A new base image registry (for example `nvcr.io`).
- An HTTP redirect target. `go.dev` redirects to `dl.google.com`, so both must be
  admitted.

Moving an existing call to a different host counts too.

## Admitting a package ecosystem

A registry host is only one of the sources an ecosystem's installs use. When you
admit an ecosystem, also check its other common sources and either admit each one
or record in the change why not:

- Git and GitHub dependencies: `github:owner/repo` and Git URLs in npm, pnpm, bun
  and yarn lockfiles download tarballs from `codeload.github.com`; Cargo and Go use
  Git hosts. A private dependency the project already has is served from its
  checkout, not the network.
- Install-script downloads: npm `postinstall` binaries, browsers and native
  prebuilds, often GitHub Release assets (`release-assets.githubusercontent.com`).
  Dependency preparation runs with scripts off, so these never come from it.
- Redirect targets of each of these.

These hosts serve arbitrary content, not one ecosystem's packages, so admitting one
is a security decision, not a registry entry. A hosted team, 17 November 2026: npm and
bun were admitted by their registries only, and a repository with a `github:`
dependency and a GitHub Release `postinstall` could not install in a thread.

## What to change in oss-sre

Admit the host for every deployment model that runs the call. Never only for
Foundry: it is an ordinary Standalone install, and hosted Kubernetes tenants need
the same capability.

| Where the call runs | Standalone installs (Foundry included) | Hosted Kubernetes tenants |
|---|---|---|
| Thread or workspace sandbox at runtime | `standalone/runtime.py`: `MODEL_AND_SUBSCRIPTION_EGRESS` (credentialed providers) or `PACKAGE_REGISTRY_EGRESS` (registries, toolchains, assets) | `sandbox-runtime/egress-proxy.yaml` allowlist and `platform-apps/` sandbox policies (`network.tf`, owner policies) |
| Releases or Dagger builds, image builds, the dependency cache | `standalone/runtime.py`: `RELEASE_BUILD_EGRESS` | The hosted build and preparation network (`managed-releases/render.py` build network, tenant preparation) when that recipe runs there |

In every case:

1. Update the human lists in `standalone/README.md` and `standalone/MANUAL_RELEASE.md`.
   They name every admitted host.
2. Keep System's own policy in step when the host is used at runtime:
   `apps/studio/server/examples/thread-minion/policy.yaml` and
   `apps/studio/server/examples/team-workspace/policy.yaml`. A sandbox policy may only
   name hosts the release admits.
3. Record each host with its port (443, or 80 for plain apt mirrors) and a short
   comment saying why it is needed.

To find every list, search oss-sre for a host they all contain:
`git grep -l openrouter.ai` for runtime lists, `git grep -l cache.nixos.org` for
build lists.

## Ship them together

The System change and the egress change must reach installs together.

- Land the oss-sre egress change first, or in the same release window. Otherwise the
  release that carries the System change ships to installs that still block its host.
- Prefer expand/contract: admit the new host before code depends on it, and remove an
  old host only after nothing calls it.
- Say in both commit messages which host was added and why, and name the other change.

## Verify

Don't treat it as done because the list changed.

- Build-time hosts: re-run the affected Releases build and read its result
  (`managed_build_results` outcome), not just its queued or running state.
- Runtime hosts: from inside a sandbox on the target install, reach the host and
  confirm success instead of a proxy 403. Check one Standalone install and one hosted
  tenant when both run the call.
- An install picks up a changed build policy only when its build sandbox is replaced.
  Confirm the live sandbox runs the new policy before calling the build fixed.
