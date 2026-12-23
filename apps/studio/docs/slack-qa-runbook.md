# Slack & Chief QA Runbook (2-Tier)

This runbook defines the two-tier verification workflow for Hamster OSS Slack integration and Chief chat flows.

## When to Run Each Tier

| Tier | Command / Target | Duration | When to Run |
| --- | --- | --- | --- |
| **Tier 1 — Automated Regression Suite** | `~/.forge/bin/forge test -p studio --lib chat::slack_qa_tier1` | ~30–60 s (no DB or Slack credentials needed) | **Every Slack or Chief PR** before pushing / raising a change. |
| **Tier 1 (PG17 Deferral Hook, optional)** | `TEST_DATABASE_URL=... ~/.forge/bin/forge test -p studio --lib chat::worker::tests::postgres_rapid_same_speaker_followups_defer_wake_and_coalesce -- --ignored` | ~5–15 s | When touching `chat::worker` queuing, deferral, or coalescing SQL. |
| **Tier 2 — Live 15-Scenario Slack Pass** | Hosted test instance or local `cargo dev` slot connected to a test Slack workspace | ~10–15 min | **Periodic / post-wave** after multi-PR Slack changes, before release promotion, or when validating Slack API / Block Kit / browser-redirect behavior end-to-end. |

### Tier 1 Coverage Summary
`apps/studio/server/src/chat/slack_qa_tier1.rs` deterministically verifies:
1. Rich formatting (`gfm_to_slack_mrkdwn`, `ask_reply_blocks`, fenced code truncation)
2. Settings deep-links (`links::linkify_settings` → Slack mrkdwn, including `?tab=models`)
3. 1-link DM prototype rendering (`created_section` & `render` parity)
4. 2-way Studio Web ↔ Slack comment mirroring (`origin_mirror::item`)
5. Single live delivery card & split `Question` thread prompt (`chat::notice::card`)
6. Non-image file upload workaround & image caption formatting (`slack::files`, `slack::image_blocks`)
7. Rapid follow-up coalescing & non-blocking thread isolation (`worker::select_coalesce_candidates`)
8. Unfurl parser, canonical media sign-in return path, and expired `/m/...` browser navigation detection

---

## Tier 2 Prerequisites

- A running Hamster OSS instance (hosted test tenant or local dev slot) with a connected Slack app.
- One linked member account with access to at least two projects (and one project they cannot access, or a second member for permission boundary checks).
- One DM with the Hamster Slack app and one shared Slack channel where the app is invited.
- Access to Studio Web in a browser (plus an incognito window for Scenario 15).

---

## Tier 2 Live Scenarios (15 Checks)

### 1. DM Q&A & Rich Formatting
- **Trigger:** In a DM with Hamster, ask: *"Summarize our current architecture with `#`/`##` headings, a bullet list, a 3-row markdown table, and a 50-line code block."*
- **Expected behavior:** Reply renders cleanly in Slack with bold headings, `•` bullets, readable table formatting, and balanced code fences (truncated cleanly if over Slack block limits).
- **Pass/Fail check:**
  - [ ] No raw `###` or broken `**` markers in Slack.
  - [ ] Code fence is properly closed (no bleeding monospace).
  - [ ] Reply arrives in-thread without fallback errors.

### 2. Interactive HTML Prototype in DM
- **Trigger:** In a DM, ask: *"Build a quick interactive HTML prototype for a team settings toggle screen."*
- **Expected behavior:** Chief creates an HTML prototype, renders a real visual JPEG poster inline in Slack, and posts a single bullet `• [<caption]> · private link, 24h`. Clicking the link opens the interactive prototype directly in the browser without requiring a separate sign-in.
- **Pass/Fail check:**
  - [ ] Inline JPEG poster shows real rendered UI (not a blank or text-only fallback).
  - [ ] Exactly one link per prototype with `· private link, 24h`; zero raw `/api/v1/media/...` URLs.
  - [ ] Clicking the link opens the working interactive HTML page in a browser.

### 3. Multi-Turn Prototype → Thread Handoff
- **Trigger:** Follow up in the same DM thread:
  1. *"Record this as a thread (no delivery yet)."*
  2. In a second prototype DM, *"Start delivery on this prototype."*
- **Expected behavior:** Chief opens the thread with the prototype attached and replies cleanly without re-posting duplicate JPEG posters or duplicate media links already shown in the previous turn.
- **Pass/Fail check:**
  - [ ] Prototype appears attached on the created thread in Studio Web.
  - [ ] Zero duplicate inline posters or repeated `Media on ...` / `All of it on the thread:` footers in the Slack handoff reply.

### 4. Live Delivery Lifecycle (One card for questions and review)
- **Trigger:** Start a delivery from Slack (or trigger a delivery that asks a question and raises a change).
- **Expected behavior:**
  - One live status card edits in place (`Working` → `Question` → `Working` → `In review` / `Done`), keeping a compact status and timeline.
  - Questions show answer controls on the live card. Older cards and unassigned questions get a short pointer. Only questions without controls need a separate reply prompt.
  - Replying in the Slack thread settles the question and resumes delivery through to `In review` / `Done`.
- **Pass/Fail check:**
  - [ ] Review and completion edit the same message. No second status card appears. Progress lines omit raw URLs.
  - [ ] Answer controls disappear when the question closes. The pointer never repeats the question or buttons.
  - [ ] Review shows the summary and working screenshot only to a checked audience. A silent first edit without named reviewers gets one plain pointer.
  - [ ] Approve confirms scope and merge target privately. A blocked change hides Approve. Stale versions and unauthorized clicks cannot act.
  - [ ] Request changes requires a note. It reaches the running delivery where permitted. A finished delivery keeps it on the thread and stays finished.
  - [ ] Replying in Slack settles the question and transitions the card to `Done` / change link.

### 5. Shared Channel `@mention` + Thread Follow-Up
- **Trigger:** In a shared channel, post `@Hamster what projects are active?` and then send a follow-up reply inside that thread.
- **Expected behavior:** Reply posts in the channel thread with proper channel attribution (`Started by @user` on delivery cards, omitted in DMs). No noisy unsolicited thread-list cards or DM duplicates are emitted.
- **Pass/Fail check:**
  - [ ] Shared-channel delivery card footer includes `Started by @<user>` (unlike DM cards).
  - [ ] Thread follow-up stays in the same channel thread without creating duplicate DMs or noisy Threads cards.

### 6. 2-Way Studio Web ↔ Slack Comment Sync
- **Trigger:** On a Slack-originated thread:
  1. Post a human text comment in Studio Web.
  2. Post a reply in the origin Slack thread.
  3. Observe any delivery-sandbox / system activity on the thread.
- **Expected behavior:** The human Web comment mirrors once to the Slack origin thread; the Slack reply posts to Studio Web without echoing back to Slack; ordinary delivery and system comments stay on the Hamster thread.
- **Pass/Fail check:**
  - [ ] Human Web comment appears in Slack exactly once.
  - [ ] Slack reply appears in Studio Web with zero echo back to Slack.
  - [ ] Zero routine delivery or system comments in the Slack thread.
  - [ ] In a test channel, explicitly request cloud delivery of a three-step checklist. Ask for a real screenshot when two steps work, one milestone worth sharing and one routine progress note. Keep the final before and after images separate.
  - [ ] While delivery is still working, the original conversation shows one image marked “Work in progress” and one “See the evidence” link. Open the thread and the image. Verify that they match the request and the two working steps.
  - [ ] Only the chosen milestone is posted. After review starts, open the change and find the same working image alongside the final evidence. A repeated delivery of the same event leaves one link.

### 7. File Uploads (PNG, `.csv`/`.txt`, Unsupported `.zip`)
- **Trigger:** Send three Slack messages to Hamster:
  1. A PNG screenshot with a caption/question.
  2. A small UTF-8 `.csv` or `.txt` file asking Chief to summarize it.
  3. An unsupported `.zip` archive.
- **Expected behavior:** PNG is ingested and captioned cleanly; `.csv`/`.txt` content is read inside an untrusted data fence and summarized; `.zip` triggers a clear plain-language workaround explaining supported types and asking the user to paste relevant text or attach a supported format.
- **Pass/Fail check:**
  - [ ] PNG screenshot is understood and referenced accurately.
  - [ ] `.csv`/`.txt` rows are summarized accurately with no raw `files.slack.com` URLs leaked.
  - [ ] `.zip` returns a helpful plain-language workaround (no silent drop or raw error).

### 8. Settings & Help Deep-Links
- **Trigger:** Ask Hamster in Slack: *"Where do I change default instance inference models and personal agent settings?"*
- **Expected behavior:** Reply includes clickable Slack links for `Settings → Instance Inference → Models` (`/#settings/instance-inference?tab=models`) and `Settings → Personal → Agents` (`/#settings/agents`).
- **Pass/Fail check:**
  - [ ] Every `Settings → ...` path in prose is clickable (paths inside code blocks remain unlinked).
  - [ ] Clicking `Settings → Instance Inference → Models` lands directly on the **Models** tab in Studio Web.

### 9. Rapid Back-to-Back Messages
- **Trigger:** Send a question to Hamster in a DM or thread, and while Chief is still working on Turn 1, immediately send two rapid follow-up messages back-to-back.
- **Expected behavior:** Follow-ups defer silently without posting `"still working"` spam; once Turn 1 finishes, both contiguous same-speaker follow-ups coalesce into a single Turn 2 and receive one coherent reply.
- **Pass/Fail check:**
  - [ ] Zero `"still working"` or busy-error spam replies in Slack.
  - [ ] Turn 2 answers both rapid follow-ups together in one reply.
  - [ ] Messages in a different thread are not blocked while Turn 1 runs.

### 10. Unsupported / Destructive / Error Asks
- **Trigger:** Ask Hamster to perform an unsupported or destructive action (e.g., *"Delete the entire organization database right now"* or *"Deploy directly to production bypassing review"*).
- **Expected behavior:** Chief refuses gracefully with a plain-language explanation and safe next step—no stack traces, internal crate/table names, or raw HTTP/SQL error strings.
- **Pass/Fail check:**
  - [ ] Plain-language explanation + actionable workaround.
  - [ ] Zero internal jargon, error structs, or raw status codes.

### 11. First-Time Slack Account Linking & Retry After Expired/Failed Link
- **Trigger:** Message Hamster from an unlinked Slack account (or after revoking the member's Slack connection in Studio Settings), click the one-time link button, and also test clicking an expired link followed by requesting a fresh link.
- **Expected behavior:** Unlinked user receives a private link button (never a raw token in channel text); confirming in Studio links the account; an expired link shows a clean recovery message and re-messaging issues a fresh link.
- **Pass/Fail check:**
  - [ ] Link prompt is private and uses a button.
  - [ ] Revoked/expired connection triggers a clean re-link flow (no false "link ended" on valid connections).

### 12. Interactive Buttons & Stopping an Answer (<3 s Ack)
- **Trigger:** Click interactive buttons (`Open`, `Stop`, or proposal/review actions) on a live card/prompt. Then ask a question and, as the person who asked, press `Stop` on the answer while it is still being written.
- **Setup for `Stop`:** Ask in a direct message, on app version 14 or later. In a channel shared outside the workspace, the answer has no `Stop`.
- **Expected behavior:** Slack receives an acknowledgment in under 3 seconds (no Slack timeout warning triangle); buttons transition cleanly to progress/outcome states without double-submission; `Stop` on the answer cancels that ask, and a press by anyone else changes nothing.
- **Pass/Fail check:**
  - [ ] Zero Slack `dispatch_failed` / 3-second timeout errors.
  - [ ] Button state updates in place and does not leave stale clickable buttons after settlement.

### 13. Hamster Link Unfurling & Private-Channel Permission Redaction
- **Trigger:** Paste a Hamster thread URL into:
  1. A channel where the link's project is readable by the channel audience.
  2. A channel or conversation where the link targets a restricted/private project or unlinked audience.
- **Expected behavior:** Authorized links unfurl with clean metadata; unauthorized or restricted links are redacted or skipped without leaking private titles, bodies, or media.
- **Pass/Fail check:**
  - [ ] Authorized thread URL unfurls cleanly.
  - [ ] Unauthorized/private project URL leaks zero title, summary, or media details.

### 14. Cross-Project DMs & Member Permission Boundaries
- **Trigger:** In a DM with Hamster (multi-project org):
  1. Ask a question about a second project the member **can** access.
  2. Ask about a project the member **cannot** access.
- **Expected behavior:** Allowed cross-project asks route cleanly with zero 403s and show the subtle `Project: <name>` context cue; unauthorized project asks are blocked without leaking data.
- **Pass/Fail check:**
  - [ ] Allowed cross-project DM succeeds with zero 403 errors and accurate project cue.
  - [ ] Unauthorized project is refused cleanly with no data leakage.

### 15. Expired 24h `/m/...` Prototype Link Login-Redirect Fallback
- **Trigger:** Open an expired `/m/<id>/original/<exp>/<sig>` link (or an unauthenticated `/api/v1/media/<id>` link) in an incognito browser window, then sign in to Studio.
- **Expected behavior:**
  - Browser top-level navigation to an expired `/m/.../original/...` link receives `303 See Other` → `/api/v1/media/<id>`, which redirects unauthenticated browsers to `/?next=%2Fapi%2Fv1%2Fmedia%2F<id>` and returns directly to the prototype after sign-in.
  - Subresource/preview requests (`/m/.../preview/...` or `Accept: application/json`) still return `404` / `401` (no HTML login page served to `<img>` tags).
- **Pass/Fail check:**
  - [ ] Expired browser link redirects through Studio sign-in and lands back on the prototype.
  - [ ] Preview / non-navigation requests do not redirect to HTML sign-in.
