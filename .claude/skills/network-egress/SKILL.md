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

Read [the canonical skill](../../../.agents/skills/network-egress/SKILL.md).
Follow its instructions and resolve resources from that directory.
