---
type: Method
title: "SDK release smoke test on office devices"
supabuild:
  status: proposed
  applies_to: [android-sdk]
  rationale: "We need one quick check before every SDK release that a real app starts, records events and flushes them. The device shelf in the office is what we have, and it takes about 30 minutes."
---
# SDK release smoke test on office devices

Owner: Jordan Kim, SDK + Reliability.

Run this before tagging any Mobile SDK release, Android or iOS.

1. Install the release candidate in the sample app on the office test devices: Pixel 7, Samsung Galaxy A54, Moto G Power, iPhone 13 and iPhone SE.
2. Connect every device to the office Wi-Fi network.
3. Cold start the sample app three times on each device. It should open in under 2 seconds with no crash or freeze.
4. Tap through the sample screens for five minutes so the app records at least 200 events.
5. Check the staging project in the Tessera dashboard. Event counts per device should match the sample app's local log within 1%.
6. Background the app, bring it back, and confirm the next flush arrives within 60 seconds.
7. Post the device list and results on the release thread. Any crash, freeze or missing events blocks the tag.
