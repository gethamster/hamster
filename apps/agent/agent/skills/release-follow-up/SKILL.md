---
name: release-follow-up
description: Promote only authorized verified delivery and distinguish build, promotion, rollout, and live outcome evidence.
---

# Release Follow Up

Inspect the actual verified commit, image digest, delivery evidence, target environment, and release policy. Use Releases for promotion and recovery. Never introduce a GitHub-triggered promotion or substitute deployment status for authorization. When a tool requires a human challenge, bind it to the exact release inputs and use the authenticated response.

Track the returned release and operation handles. Distinguish build success, promotion admitted, rollout completed, and relevant live tenant or user behavior verified. State which evidence exists and which gate remains. Use Signals observations for follow-up without inventing availability or incident resolution.

If promotion or verification fails, inspect the current state before recovery. Use only authorized rollback or repair actions with stable operation identity and bounds. A disappearance of an alert is insufficient evidence of resolution. Preserve a clear record of what changed, what was observed, and what remains blocked.
