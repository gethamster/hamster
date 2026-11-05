---
type: Reference
title: "Android crash breakdown since v3.2"
supabuild:
  applies_to: [android-sdk]
---
# Android crash breakdown since v3.2

Owner: Jordan Kim, SDK + Reliability. Updated Nov 3 from `sdk-symbolicator`, Android SDK 3.2.0 to 3.2.4.

Crash-free sessions on Android went from 99.6% on 3.1.x to 98.4% after 3.2.0 shipped in May, about 4x the crash rate. They are at 98.6% on 3.2.4.

Share of Android SDK crashes by failure mode, May through October, about 61,000 reports:

- ANR on the metric flush over LTE: 47%. Mostly mid-range devices on a cellular connection, flush running on the main thread.
- AsyncStorage race on cold start: 31%. Flush reads storage before hydration finishes, then throws on a null queue.
- Other: 22%. Spread across about 40 signatures, none above 2%.

Before the mapping upload went into CI on Sep 9, about 70% of these reports had obfuscated frames and could not be read. In June we counted most ANRs as part of the AsyncStorage race, which is why the flush ANR looked smaller than it was. Retained reports from 3.2.0 to 3.2.3 were re-symbolicated in late September with mappings rebuilt from the tagged commits, and the shares above include them. After that, 96% of the reports in this breakdown have readable frames.

3.3.0-rc2 is the first build with the flush fixes and goes to staging once #5412 merges. It has not been run on a throttled LTE profile yet.
