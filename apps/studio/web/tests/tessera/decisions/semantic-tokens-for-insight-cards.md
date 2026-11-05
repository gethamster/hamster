---
type: Decision
title: "Insight cards use Design System v2.0 semantic tokens"
supabuild:
  status: proposed
  applies_to: [design-system, insight-cards, anomaly-detection]
  rationale: "Insight cards still use hex values copied from the old dashboard, and three of them fail WCAG AA contrast in dark mode. Moving them to semantic tokens fixes contrast in one place and gives us dark mode for free."
  links:
    - rel: references
      target: ../features/anomaly-detection.md
---
# Insight cards use Design System v2.0 semantic tokens

Owner: Priya Sharma, Design. Co-owner: Sarah Chen.

Applies to every insight card, including the cards [anomaly detection](../features/anomaly-detection.md) writes.

- Cards use Design System v2.0 semantic tokens only (`surface.card`, `text.primary`, `text.muted`, `signal.up`, `signal.down`, `signal.neutral`). No hex values in card components.
- Every token pair on a card meets WCAG 2.1 AA in light and dark mode: 4.5:1 for text, 3:1 for icons, chart lines and the card border (success criteria 1.4.3 and 1.4.11).
- Up and down moves are never shown by color alone. The card also shows an arrow and the signed percentage.
- Dark mode follows the customer's dashboard theme setting.

Open item: the sparkline line on `surface.card` is 2.6:1 in dark mode today. I have two lighter `signal.neutral` values in Figma and want Sarah to pick one by Wednesday morning.
