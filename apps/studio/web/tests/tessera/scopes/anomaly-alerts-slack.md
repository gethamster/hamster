---
type: Scope
title: "Send anomaly insights to a customer's Slack alert channel"
supabuild:
  status: proposed
  applies_to: [anomaly-detection, insight-alerts]
  rationale: "Pro and Enterprise customers asked for anomaly insights where their on-call already looks. Slack first, PagerDuty and webhooks later."
  links:
    - rel: depends_on
      target: ../features/anomaly-detection.md
    - rel: constrained_by
      target: ../decisions/anomaly-rollout-gates.md
---
# Send anomaly insights to a customer's Slack alert channel

Owner: Sarah Chen.

## Requirements

1. A customer admin picks one Slack channel for anomaly insights in Tessera Connect settings.
2. Each new anomaly insight posts one Slack message: cohort, metric, size of the move, time window and a link to the insight card.
3. Only customers inside the current anomaly rollout step get messages.
4. The same insight never posts twice, including after a retry.
5. At most 10 messages per channel per hour. Extra insights roll up into one summary message.

## Acceptance criteria

- Tests cover the rollout-step check, the duplicate check and the hourly cap.
- With no channel configured, nothing is sent and nothing errors.
- The feature flag is off by default.

Out of scope: PagerDuty, webhooks, and Slack message design beyond plain text.
