---
type: Method
title: "Anomaly rollout step review"
supabuild:
  status: proposed
  applies_to: [anomaly-detection, insight-alerts]
  rationale: "The 5% review took a day of digging through dashboards because nobody agreed on which numbers to pull. Writing the review down means the 25% review and the 100% step use the same numbers."
  links:
    - rel: depends_on
      target: ../decisions/anomaly-rollout-gates.md
---
# Anomaly rollout step review

Owner: Marcus Rodriguez. Co-owner: Sarah Chen.

Run this on the last day of every 7-day hold in [anomaly-rollout-gates.md](../decisions/anomaly-rollout-gates.md), before anyone moves the flag.

1. Pull the false-positive rate on labelled baseline traffic for each day of the window. The bar is under 8% false positives, and one day over it means the step holds for another 7 days.
2. Count insight cards per customer in the step (and Slack messages once [the Slack alerts scope](../scopes/anomaly-alerts-slack.md) is live, checking that no channel hit the 10 per hour cap more than twice).
3. Check `anomaly-explainer` spend per customer against the tier ceiling.
4. Check `analytics-read-replica` lag for the window. Card refreshes read from the replica, so a lag spike can look like a quiet week.
5. Post the numbers and the go or hold call on the Anomaly Detection thread.
6. For the 100% step, Sarah signs off on the thread before the flag changes.
