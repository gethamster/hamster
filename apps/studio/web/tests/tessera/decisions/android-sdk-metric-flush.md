---
type: Decision
title: "Android SDK holds the first metric flush until storage is hydrated"
supabuild:
  status: proposed
  applies_to: [android-sdk]
  rationale: "Android crash rate went up 4x after v3.2. Two of the three failure modes are the flush: an AsyncStorage race on cold start, and an ANR when the metric flush runs over LTE."
---
# Android SDK holds the first metric flush until storage is hydrated

Owner: Jordan Kim, SDK + Reliability.

For Mobile SDK v3.3 on Android:

- No metric flush starts before AsyncStorage hydration completes on cold start. Events recorded before that wait in an in-memory queue.
- Flushes run off the main thread and send batches, never one request per event.
- On a slow or metered connection the flush backs off and retries later. It never blocks app startup.
- The ProGuard symbol table fix ships in the same release but is tracked separately.
