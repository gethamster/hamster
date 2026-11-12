---
name: interface-compatibility
description: >-
  Use whenever a System change alters what one separately released component
  sends to or accepts from another: a route, request or response field, header,
  gRPC method, tool or operation the other side relies on, a file layout an
  image offers the agent, or a new call between two components. Studio, the
  agent and thread owner, sandbox access, the model broker, sandbox preview,
  thread images, OpenShell and Signals release one at a time and run in mixed
  versions, so the provider must serve the old and the new form, and
  `contracts/interfaces.json` must say so before a consumer depends on it.
metadata:
  audience: "contributors"
---

Read [the canonical skill](../../../.agents/skills/interface-compatibility/SKILL.md).
Follow its instructions and resolve resources from that directory.
