---
type: Lesson
title: "Check ProGuard mappings before triaging Android crashes"
supabuild:
  status: proposed
  applies_to: [android-sdk]
  capture_id: tessera-android-unsymbolicated-triage
  source: ["result:notes/android-crash-breakdown.md"]
  rationale: "Between May and September we ranked Android crashes from traces that were mostly obfuscated, and we put the flush ANR under the AsyncStorage race. The June 5 v3.3 date slipped on that."
---
# Check ProGuard mappings before triaging Android crashes

Owner: Jordan Kim.

Before ranking or assigning any Android SDK crash, open the report in `sdk-symbolicator` and confirm the mapping for that SDK version and build number is there and the frames resolve to real class and method names. If the frames still read like `a.b.c`, stop triage, get the mapping uploaded or the build fixed, and re-run symbolication first.

When you post a crash breakdown, say what share of reports were symbolicated. Anything under 90% goes in the post as a caveat, and nobody picks a fix from it yet.

See the [crash breakdown](../notes/android-crash-breakdown.md) for what changed once the traces were readable.
