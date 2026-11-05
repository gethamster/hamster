---
type: Lesson
title: "Reproduce Android flush bugs on a throttled LTE profile"
supabuild:
  status: proposed
  applies_to: [android-sdk]
  capture_id: tessera-android-flush-wifi-repro
  source: ["thread-operation:seed-thread-android-flush/message-operation:seed-jordan-lte-correction"]
  rationale: "Jordan corrected a flush fix that was verified on office Wi-Fi. The ANR only shows up when the flush runs over LTE."
---
# Reproduce Android flush bugs on a throttled LTE profile

When a change touches the Android SDK metric flush, reproduce the bug and verify the fix with the emulator network profile set to LTE, after a cold start. A pass on Wi-Fi alone does not count as verified. Say in the thread result which network profile was used.
