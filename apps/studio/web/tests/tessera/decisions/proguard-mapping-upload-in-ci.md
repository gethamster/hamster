---
type: Decision
title: "Android release builds upload ProGuard mappings from CI"
supabuild:
  status: proposed
  applies_to: [android-sdk]
  rationale: "We lost most of June reading obfuscated stack traces, and the flush ANR got blamed on the AsyncStorage race because nobody could read the frames. If the mapping is uploaded by CI on every release build, that can't happen again."
  links:
    - rel: references
      target: android-sdk-metric-flush.md
---
# Android release builds upload ProGuard mappings from CI

Owner: Jordan Kim, SDK + Reliability.

- Every Android SDK release build uploads its ProGuard `mapping.txt` to `sdk-symbolicator` as a CI step, keyed by SDK version and build number.
- The upload runs after the minified build and before the artifact is published. If the upload fails or the mapping file is missing, the build fails. Nobody publishes a release by hand to get around it.
- Release candidates count as release builds, so 3.3.0-rc2 and every later rc has its mapping uploaded.
- Mappings are kept for every version still reporting crashes, at least 18 months.
- Local and debug builds are not minified and skip the step.
- Rollback: remove the CI step in one commit. Builds keep publishing, but new crash reports come back unreadable, so we would only do that if `sdk-symbolicator` itself is down for more than a day.

This went in on Sep 9. Crash traces from 3.2.x builds after that date are readable, see the [metric flush decision](android-sdk-metric-flush.md) for what they showed.
