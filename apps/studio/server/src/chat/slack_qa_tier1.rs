//! Tier 1 automated Slack QA suite.
//!
//! Fast, self-contained, deterministic regression suite exercising the 8 core Slack invariants
//! without requiring PostgreSQL or live Slack credentials. Run before every Slack PR:
//!
//! ```sh
//! ~/.forge/bin/forge test -p studio --lib chat::slack_qa_tier1
//! ```
//!
//! For the companion live Slack runbook (15 end-to-end scenarios), see
//! `apps/studio/docs/slack-qa-runbook.md`.

use adam_channel_slack::card::CardChild;
use axum::http::{HeaderMap, HeaderValue, header};
use serde_json::json;
use uuid::Uuid;

use super::{
    Message, Provider, SharedFile,
    media::{self, CreatedItem, Image, Item, Reach, Shown},
    notice::{self, CardState},
    origin_mirror::{self, Item as MirrorItem},
    slack::{
        self, AskActionButton,
        files::{TextFile, UnsupportedFile, UnsupportedReason},
        markdown::{
            gfm_to_slack_mrkdwn, gfm_to_slack_mrkdwn_untrusted, truncate_markdown_utf16,
            truncate_mrkdwn,
        },
    },
    unfurl::{UnfurlTarget, parse_unfurl_url},
    worker::{merge_coalesced_message, select_coalesce_candidates},
};
use crate::{media::MemberLinks, system_mcp::links};

// ---------------------------------------------------------------------------
// 1. Rich formatting (headings, bullets, tables, fenced code truncation)
// ---------------------------------------------------------------------------

#[test]
fn invariant_1_rich_formatting_headings_bullets_tables_and_fenced_code_truncation() {
    let gfm = "\
# Release Summary

## Highlights
- Added 2-tier Slack QA suite
- Unified DM prototype links

| Check | Status |
| --- | --- |
| Tier 1 | Pass |
| Tier 2 | Runbook |

```rust
fn main() {
    println!(\"hello\");
}
```";
    let mrkdwn = gfm_to_slack_mrkdwn(gfm);
    assert!(mrkdwn.contains("# Release Summary"), "heading 1: {mrkdwn}");
    assert!(mrkdwn.contains("## Highlights"), "heading 2: {mrkdwn}");
    assert!(
        mrkdwn.contains("- Added 2-tier Slack QA suite"),
        "bullet list: {mrkdwn}"
    );
    assert!(
        mrkdwn.contains("• *Tier 1* — Status: Pass"),
        "table converted to compact bullet: {mrkdwn}"
    );
    assert!(mrkdwn.contains("```"), "fenced code preserved: {mrkdwn}");

    let untrusted = gfm_to_slack_mrkdwn_untrusted("**Alert** for @channel & <script>");
    assert!(untrusted.contains("*Alert*"), "untrusted bold: {untrusted}");
    assert!(
        untrusted.contains("@\u{200b}channel"),
        "broadcast mention neutralized with ZWS: {untrusted}"
    );
    assert!(
        untrusted.contains("&amp;"),
        "ampersand escaped: {untrusted}"
    );
    assert!(
        untrusted.contains("&lt;") && untrusted.contains("&gt;") && !untrusted.contains("<script>"),
        "angle brackets escaped: {untrusted}"
    );

    // Fenced code truncation keeps fences closed and respects character / UTF-16 budgets.
    let long_code = format!(
        "```rust\n{}\n```",
        (1..=40)
            .map(|i| format!("let line_{i} = \"value_{i}\";"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let cut_mrkdwn = truncate_mrkdwn(&long_code, 160);
    assert!(
        cut_mrkdwn.chars().count() <= 160,
        "mrkdwn budget: {cut_mrkdwn}"
    );
    assert_eq!(
        cut_mrkdwn.matches("```").count() % 2,
        0,
        "truncated mrkdwn code fence must stay balanced: {cut_mrkdwn}"
    );

    let cut_utf16 = truncate_markdown_utf16(&long_code, 160);
    assert!(
        cut_utf16.encode_utf16().count() <= 160,
        "utf16 budget: {cut_utf16}"
    );
    assert_eq!(
        cut_utf16.matches("```").count() % 2,
        0,
        "truncated markdown code fence must stay balanced: {cut_utf16}"
    );

    // ask_reply_blocks composes markdown body + inline image + primary action + subtle project cue.
    let image = Image {
        media_id: Some(Uuid::new_v4()),
        url: "https://studio.example/m/p/preview/1/sig".into(),
        caption: "Dashboard poster".into(),
        slack_file: None,
    };
    let action = AskActionButton {
        action_id: "open_source_setup",
        label: "Connect GitHub".into(),
        url: "https://studio.example/#settings/instance-source".into(),
    };
    let blocks = slack::ask_reply_blocks(
        "Here is the summary.",
        &[image],
        Some(&action),
        Some("System"),
        None,
    )
    .expect("blocks should render within Slack markdown limit");
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[0]["type"], "markdown");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[2]["type"], "actions");
    assert_eq!(blocks[2]["elements"][0]["style"], "primary");
    assert_eq!(blocks[3]["type"], "context");
    assert_eq!(blocks[3]["elements"][0]["text"], "Project: System");

    // Exceeding Slack's markdown block limit falls back to None (plain text path).
    let oversized = "x".repeat(slack::api::MARKDOWN_TEXT_MAX + 1);
    assert!(slack::ask_reply_blocks(&oversized, &[], None, Some("System"), None).is_none());
}

// ---------------------------------------------------------------------------
// 2. Settings deep-links across Slack markdown & mrkdwn
// ---------------------------------------------------------------------------

#[test]
fn invariant_2_settings_deep_links_across_markdown_and_mrkdwn() {
    let origin = "https://studio.example/";
    let raw = "Open Settings → Instance Inference → Models to pick a default, or check \
               **Settings → Personal → Agents** and `Settings → Instance → Alerts`.";
    let linked = links::linkify_settings(raw, origin);

    assert!(
        linked.contains(
            "[Settings → Instance Inference → Models](https://studio.example/#settings/instance-inference?tab=models)"
        ),
        "Models sub-tab link missing: {linked}"
    );
    assert!(
        linked.contains(
            "**[Settings → Personal → Agents](https://studio.example/#settings/agents)**"
        ),
        "bold Settings link missing: {linked}"
    );
    assert!(
        linked.contains("`Settings → Instance → Alerts`"),
        "inline code must not be linkified: {linked}"
    );

    // Converting to Slack mrkdwn yields clickable Slack <url|label> links with ?tab=models intact.
    let mrkdwn = gfm_to_slack_mrkdwn(&linked);
    assert!(
        mrkdwn.contains(
            "<https://studio.example/#settings/instance-inference?tab=models|Settings → Instance Inference → Models>"
        ),
        "Slack mrkdwn link missing: {mrkdwn}"
    );
    assert!(
        mrkdwn.contains("<https://studio.example/#settings/agents|Settings → Personal → Agents>"),
        "Slack mrkdwn Personal Agents link missing: {mrkdwn}"
    );
    // Idempotency: running linkify_settings twice never double-wraps.
    assert_eq!(links::linkify_settings(&linked, origin), linked);
}

// ---------------------------------------------------------------------------
// 3. 1-link DM prototype rendering (`created_section` & `render` parity)
// ---------------------------------------------------------------------------

#[test]
fn invariant_3_dm_one_link_prototype_rendering_parity() {
    let origin = "https://studio.example/";
    let proto_id = Uuid::new_v4();
    let thread_id = Uuid::new_v4();
    let member_url = "https://studio.example/m/proto/original/1900000000/sig";
    let preview_url = "https://studio.example/m/proto/preview/1900000000/sig";

    let created = CreatedItem {
        id: proto_id,
        caption: "Checkout flow [v2]".into(),
        thread_ids: vec![thread_id],
    };
    let member_links = vec![MemberLinks {
        media_id: proto_id,
        url: member_url.into(),
        preview_url: Some(preview_url.into()),
        expires_at: chrono::Utc::now(),
    }];

    // DM (Reach::Member): both render_created (used by created_section) and render emit the exact
    // same single private link bullet, omit sign-in prompt, omit raw /api/v1/media/, and omit
    // "All of it on the thread:" when more == 0.
    let dm_created =
        media::render_created(origin, &[(created.clone(), Reach::Member)], &member_links);
    let dm_thread = media::render(
        origin,
        &[Shown {
            thread: thread_id,
            title: "Checkout".into(),
            items: vec![Item {
                id: proto_id,
                caption: "Checkout flow [v2]".into(),
                video: false,
                page: true,
                media_type: "text/html".into(),
                member_link: Some(member_url.into()),
                inline: Some(preview_url.into()),
            }],
            more: 0,
        }],
    );

    let expected_dm_bullet =
        format!("• [Checkout flow \\[v2\\]]({member_url}) · private link, 24h");
    assert_eq!(
        dm_created.text,
        format!("\n\n**Interactive prototypes**:\n{expected_dm_bullet}")
    );
    assert_eq!(
        dm_thread,
        format!("\n\n**Media on Checkout**:\n{expected_dm_bullet}")
    );
    assert_eq!(dm_created.images.len(), 1);
    assert_eq!(dm_created.images[0].url, preview_url);
    for text in [&dm_created.text, &dm_thread] {
        assert!(text.contains("· private link, 24h"), "{text}");
        assert!(
            !text.contains("/api/v1/media/"),
            "no raw media URL in DM: {text}"
        );
        assert!(!text.contains("sign in to Hamster to open"), "{text}");
        assert!(!text.contains("All of it on the thread"), "{text}");
        assert!(!text.contains("more on the thread"), "{text}");
    }

    // Shared channel (Reach::Shared): both emit sign-in prompt + canonical /api/v1/media/<id>.
    let shared_created = media::render_created(origin, &[(created, Reach::Shared)], &[]);
    let shared_thread = media::render(
        origin,
        &[Shown {
            thread: thread_id,
            title: "Checkout".into(),
            items: vec![Item {
                id: proto_id,
                caption: "Checkout flow [v2]".into(),
                video: false,
                page: true,
                media_type: "text/html".into(),
                member_link: None,
                inline: None,
            }],
            more: 0,
        }],
    );
    let expected_shared_bullet =
        format!("• [Checkout flow \\[v2\\]](https://studio.example/api/v1/media/{proto_id})");
    assert_eq!(
        shared_created.text,
        format!("\n\n**Interactive prototypes**:\n{expected_shared_bullet}")
    );
    assert_eq!(
        shared_thread,
        format!(
            "\n\n**Media on Checkout** (sign in to Hamster to open):\n{expected_shared_bullet}"
        )
    );
    assert!(shared_created.images.is_empty());
    for text in [&shared_created.text, &shared_thread] {
        assert!(!text.contains("private link, 24h"), "{text}");
    }
}

// ---------------------------------------------------------------------------
// 4. 2-way Web comment mirroring (`origin_mirror::item`)
// ---------------------------------------------------------------------------

#[test]
fn invariant_4_two_way_web_comment_mirroring_classification() {
    let human_comment = json!({
        "change": "comment",
        "body": "Looks good — let's merge after CI.",
        "data": {"mediaIds": []},
        "by": {"memberId": "member-1", "name": "Edwin"}
    });
    assert_eq!(
        origin_mirror::item(&human_comment),
        Some(MirrorItem::Comment)
    );

    let media_comment = json!({
        "change": "comment",
        "body": "Updated screenshot",
        "data": {"mediaIds": [Uuid::new_v4().to_string()]},
        "by": {"memberId": "member-1", "name": "Edwin"}
    });
    assert_eq!(origin_mirror::item(&media_comment), Some(MirrorItem::Media));

    let delivery_sandbox_comment = json!({
        "change": "comment",
        "body": "Running cargo test now...",
        "data": {"agent": "delivery-sandbox", "mediaIds": []},
        "by": {"memberId": "member-1", "name": "Delivery"}
    });
    assert_eq!(origin_mirror::item(&delivery_sandbox_comment), None);

    let system_null_by = json!({
        "change": "comment",
        "body": "Automatic status note",
        "data": {"mediaIds": []},
        "by": null
    });
    assert_eq!(origin_mirror::item(&system_null_by), None);

    let system_no_member = json!({
        "change": "comment",
        "body": "System notice",
        "data": {"mediaIds": []},
        "by": {"name": "System"}
    });
    assert_eq!(origin_mirror::item(&system_no_member), None);

    let slack_echo_text = json!({
        "change": "comment",
        "body": "Reply posted from Slack",
        "data": {"via": "slack", "mediaIds": []},
        "by": {"memberId": "member-1", "name": "Edwin"}
    });
    assert_eq!(origin_mirror::item(&slack_echo_text), None);

    let slack_echo_media = json!({
        "change": "comment",
        "body": "Image posted from Slack",
        "data": {"via": "slack", "mediaIds": [Uuid::new_v4().to_string()]},
        "by": {"memberId": "member-1", "name": "Edwin"}
    });
    assert_eq!(origin_mirror::item(&slack_echo_media), None);

    assert_eq!(
        origin_mirror::item(&json!({"change": "change"})),
        Some(MirrorItem::Change)
    );
    assert_eq!(
        origin_mirror::item(&json!({"change": "proposal"})),
        Some(MirrorItem::Proposal)
    );
}

// ---------------------------------------------------------------------------
// 5. Compact delivery card & split `Question` card (`chat::notice::card`)
// ---------------------------------------------------------------------------

#[test]
fn invariant_5_compact_delivery_card_and_split_question_card() {
    let data = json!({
        "title": "Fix Slack delivery card",
        "progress": "Running tests on https://internal.example/secret-url now",
        "repository": "gethamster/oss-system",
        "studioUrl": "https://studio.example/threads/11111111-1111-1111-1111-111111111111",
        "questions": [{
            "id": "22222222-2222-2222-2222-222222222222",
            "question": "Should we keep the legacy route for one release?"
        }]
    });

    let mut state = CardState::default();
    state.record("started", "started:1", &data, 1_700_000_000);

    // Compact live card in a DM: status text + muted footer (no "Started by").
    let live_dm = notice::card(
        Provider::Slack,
        "progress",
        &data,
        &state,
        Some("U_STARTER"),
        true,
    );
    assert_eq!(live_dm.children.len(), 2, "expected status and timeline");
    match &live_dm.children[0] {
        CardChild::Text { content, .. } => {
            assert!(content.contains("*Fix Slack delivery card*"), "{content}");
            assert!(content.contains("● *Working*"), "{content}");
            assert!(
                !content.contains("https://internal.example"),
                "raw URL must be stripped from progress: {content}"
            );
        }
        other => panic!("expected status text block, got {other:?}"),
    }
    match &live_dm.children[1] {
        CardChild::Text { content, .. } => {
            assert!(
                !content.contains("Started by"),
                "DM omits Started by: {content}"
            );
            assert!(content.contains("gethamster/oss-system"), "{content}");
        }
        other => panic!("expected muted footer block, got {other:?}"),
    }

    // Shared channel includes "Started by <@U_STARTER>".
    let live_shared = notice::card(
        Provider::Slack,
        "progress",
        &data,
        &state,
        Some("U_STARTER"),
        false,
    );
    match &live_shared.children[1] {
        CardChild::Text { content, .. } => {
            assert!(
                content.contains("Started by <@U_STARTER>"),
                "shared channel footer must attribute starter: {content}"
            );
        }
        other => panic!("expected muted footer block, got {other:?}"),
    }

    // When controls are unavailable the question falls back to a reply prompt. The
    // short notice is a lightweight thread prompt with zero duplicate buttons.
    state.record("question", "question:1", &data, 1_700_000_060);
    let live_question = notice::card(
        Provider::Slack,
        "question",
        &data,
        &state,
        Some("U_STARTER"),
        true,
    );
    assert_eq!(live_question.children.len(), 3);
    if let CardChild::Text { content, .. } = &live_question.children[0] {
        assert!(
            content.contains("💬 *Question* — Waiting for an answer."),
            "{content}"
        );
        assert!(
            !content.contains("legacy route"),
            "live card must not duplicate full question body: {content}"
        );
    }

    let short_question = notice::question_prompt(Provider::Slack, &data);
    assert!(
        short_question
            .children
            .iter()
            .all(|child| !matches!(child, CardChild::Actions { .. })),
        "split question thread prompt must not duplicate buttons: {short_question:?}"
    );
    let short_text: String = short_question
        .children
        .iter()
        .filter_map(|child| match child {
            CardChild::Text { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        short_text.starts_with("Should we keep the legacy route for one release?"),
        "{short_text}"
    );
    assert!(
        !short_text.contains("> Should we keep the legacy route for one release?"),
        "{short_text}"
    );
    assert!(
        short_text.contains("Reply in this thread to answer."),
        "{short_text}"
    );
}

// ---------------------------------------------------------------------------
// 6. Non-image file upload workaround & image caption formatting
// ---------------------------------------------------------------------------

#[test]
fn invariant_6_non_image_file_upload_workaround_and_image_caption_formatting() {
    let unsupported = vec![UnsupportedFile {
        file_id: "F_ZIP".into(),
        name: "logs[2026]`bad`.zip\nsecond-line".into(),
        media_type: Some("application/zip".into()),
        size: Some(42_000),
        reason: UnsupportedReason::BinaryOrUnsupportedType,
        permalink: "https://files.slack.com/files-pri/T1-F_ZIP/logs.zip".into(),
    }];
    let summary = slack::files::unsupported_summary(&unsupported);
    assert!(
        summary.contains("logs2026bad.zip"),
        "filename must be sanitized: {summary}"
    );
    assert!(
        summary.contains("plain UTF-8 text or code files"),
        "reason missing: {summary}"
    );
    assert!(
        summary.contains("Paste the relevant text snippet directly in Slack"),
        "workaround guidance missing: {summary}"
    );
    assert!(
        !summary.contains("files.slack.com"),
        "summary must not leak raw Slack file URLs: {summary}"
    );

    let text_files = vec![TextFile {
        file_id: "F_CSV".into(),
        name: "metrics.csv".into(),
        media_type: "text/csv".into(),
        size: 27,
        content: "metric,value\nlatency_ms,42\n".into(),
        permalink: "https://files.slack.com/files-pri/T1-F_CSV/metrics.csv".into(),
    }];
    let formatted = slack::files::format_chief_attachments(&text_files, &unsupported, 8_192);
    assert!(
        formatted.contains("Attached Slack text file \"metrics.csv\""),
        "{formatted}"
    );
    assert!(formatted.contains("latency_ms,42"), "{formatted}");
    assert!(formatted.contains("untrusted file data"), "{formatted}");
    assert!(
        !formatted.contains("files.slack.com"),
        "no raw Slack URLs: {formatted}"
    );

    // Image caption formatting: non-empty caption sets title + alt_text; empty caption omits
    // title and uses "Image" alt_text; overlong caption is bounded to 2000 chars with ellipsis.
    let long_caption = "a".repeat(2_050);
    let images = vec![
        Image {
            media_id: Some(Uuid::new_v4()),
            url: "https://studio.example/m/1/preview/1/sig".into(),
            caption: "Before vs after".into(),
            slack_file: None,
        },
        Image {
            media_id: Some(Uuid::new_v4()),
            url: "https://studio.example/m/2/preview/1/sig".into(),
            caption: "   ".into(),
            slack_file: None,
        },
        Image {
            media_id: Some(Uuid::new_v4()),
            url: "https://studio.example/m/3/preview/1/sig".into(),
            caption: long_caption,
            slack_file: None,
        },
    ];
    let blocks = slack::image_blocks("Screenshots:", &images).expect("image blocks");
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[1]["title"]["text"], "Before vs after");
    assert_eq!(blocks[1]["alt_text"], "Before vs after");
    assert!(
        blocks[2].get("title").is_none(),
        "blank caption must omit title"
    );
    assert_eq!(blocks[2]["alt_text"], "Image");
    let bounded_title = blocks[3]["title"]["text"].as_str().expect("bounded title");
    assert_eq!(bounded_title.chars().count(), 2_000);
    assert!(bounded_title.ends_with('…'));
}

// ---------------------------------------------------------------------------
// 7. Rapid follow-up coalescing & non-blocking deferral logic
// ---------------------------------------------------------------------------

fn sample_message(user: &str, thread: &str, text: &str, files: Vec<SharedFile>) -> Message {
    Message {
        user: user.into(),
        conversation: "C_TEAM".into(),
        thread: thread.into(),
        in_thread: true,
        text: text.into(),
        direct: false,
        mention: false,
        mentions_other: false,
        files,
    }
}

#[test]
fn invariant_7_rapid_followup_coalescing_preserves_fifo_dedups_files_and_isolates_threads() {
    let mut base = sample_message(
        "U_ALICE",
        "1700.1",
        "First follow-up",
        vec![SharedFile {
            id: "F1".into(),
            name: "a.png".into(),
        }],
    );

    let queued = vec![
        // Another thread in the same channel is ignored (non-blocking across threads).
        (
            "ev_other_thread".into(),
            sample_message("U_ALICE", "1700.99", "Unrelated thread", vec![]),
        ),
        // Same speaker in same thread coalesces and deduplicates file F1 while adding F2.
        (
            "ev_2".into(),
            sample_message(
                "U_ALICE",
                "1700.1",
                "Second follow-up",
                vec![
                    SharedFile {
                        id: "F1".into(),
                        name: "a.png".into(),
                    },
                    SharedFile {
                        id: "F2".into(),
                        name: "b.csv".into(),
                    },
                ],
            ),
        ),
        // Different speaker stops coalescing immediately (strict FIFO across actors).
        (
            "ev_3_bob".into(),
            sample_message("U_BOB", "1700.1", "Bob's message", vec![]),
        ),
        // Alice's message after Bob must NOT jump ahead of Bob.
        (
            "ev_4_alice_after_bob".into(),
            sample_message("U_ALICE", "1700.1", "After Bob", vec![]),
        ),
    ];

    let selected = select_coalesce_candidates(&base, queued);
    let ids: Vec<&str> = selected.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, vec!["ev_2"]);

    for (_, msg) in selected {
        merge_coalesced_message(&mut base, msg);
    }
    assert_eq!(base.text, "First follow-up\n\nSecond follow-up");
    assert_eq!(base.files.len(), 2);
    assert_eq!(base.files[0].id, "F1");
    assert_eq!(base.files[1].id, "F2");

    // A non-DM stop word also breaks coalescing so cancellation is never swallowed into a turn.
    let stop_check = select_coalesce_candidates(
        &base,
        vec![(
            "ev_stop".into(),
            sample_message("U_ALICE", "1700.1", "stop", vec![]),
        )],
    );
    assert!(stop_check.is_empty(), "stop word must not be coalesced");
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; run `forge test -p studio --lib chat::worker::tests::postgres_rapid_same_speaker_followups_defer_wake_and_coalesce -- --ignored` for full PG17 deferral + wakeup + coalescing verification"]
fn invariant_7_pg17_deferral_and_coalescing_hook_documented() {
    // Full PostgreSQL 17 deferral, non-blocking head-of-line isolation, and wakeup tests live in:
    // - chat::worker::tests::postgres_rapid_same_speaker_followups_defer_wake_and_coalesce
    // - chat::worker::tests::postgres_busy_thread_does_not_head_of_line_block_other_thread
    // - chat::worker::tests::postgres_different_speaker_followups_run_fifo_without_merging
}

// ---------------------------------------------------------------------------
// 8. Unfurl / media link safety invariants
// ---------------------------------------------------------------------------

#[test]
fn invariant_8_unfurl_and_media_link_safety_invariants() {
    let thread_id = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let doc_id = Uuid::new_v4();
    let media_id = Uuid::new_v4();

    // Unfurl parser accepts canonical Studio routes on expected host only.
    assert_eq!(
        parse_unfurl_url(
            &format!("https://studio.example/threads/{thread_id}"),
            "studio.example"
        ),
        Some(UnfurlTarget::Thread(thread_id))
    );
    assert_eq!(
        parse_unfurl_url(
            &format!("https://studio.example/projects/{project_id}/knowledge/{doc_id}"),
            "studio.example"
        ),
        Some(UnfurlTarget::Knowledge {
            project: project_id,
            doc: doc_id,
        })
    );
    for unsafe_url in [
        format!("https://evil.example/threads/{thread_id}"),
        format!("javascript://studio.example/threads/{thread_id}"),
        "https://studio.example/threads/not-a-uuid".into(),
        format!("https://studio.example/api/v1/media/{media_id}"),
    ] {
        assert_eq!(
            parse_unfurl_url(&unsafe_url, "studio.example"),
            None,
            "unsafe or non-unfurlable URL must be rejected: {unsafe_url}"
        );
    }

    // Canonical media sign-in return path: accepts /api/v1/media/<uuid> (+ optional theme) only.
    let canonical = format!("/api/v1/media/{media_id}");
    let dark = format!("/api/v1/media/{media_id}?theme=dark");
    let light = format!("/api/v1/media/{media_id}?theme=light");
    assert_eq!(
        studio_identity::auth::sign_in_return(&canonical),
        Some(canonical.as_str())
    );
    assert_eq!(
        studio_identity::auth::sign_in_return(&dark),
        Some(dark.as_str())
    );
    assert_eq!(
        studio_identity::auth::sign_in_return(&light),
        Some(light.as_str())
    );

    for rejected in [
        format!("/api/v1/media/{media_id}/preview"),
        format!("/api/v1/media/{media_id}?theme=evil"),
        format!("/api/v1/media/{media_id}?next=/admin"),
        format!("/api/v1/media/{}", media_id.to_string().to_uppercase()),
        "//evil.example/api/v1/media/foo".into(),
        "https://evil.example/api/v1/media/foo".into(),
    ] {
        assert_eq!(
            studio_identity::auth::sign_in_return(&rejected),
            None,
            "non-canonical media return path must be rejected: {rejected}"
        );
    }

    // Expired 24h /m/... link fallback routing: browser top-level navigations qualify for
    // 303 redirect to /api/v1/media/<id> (login fallback), while subresource/API fetches stay 404.
    let mut nav_headers = HeaderMap::new();
    nav_headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
    nav_headers.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
    assert!(crate::media::is_document_navigation(&nav_headers));

    let mut accept_html = HeaderMap::new();
    accept_html.insert(
        header::ACCEPT,
        HeaderValue::from_static("text/html,application/xhtml+xml;q=0.9,*/*;q=0.8"),
    );
    assert!(crate::media::is_document_navigation(&accept_html));

    let mut img_headers = HeaderMap::new();
    img_headers.insert("sec-fetch-dest", HeaderValue::from_static("image"));
    img_headers.insert("sec-fetch-mode", HeaderValue::from_static("no-cors"));
    assert!(!crate::media::is_document_navigation(&img_headers));

    let mut api_headers = HeaderMap::new();
    api_headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    assert!(!crate::media::is_document_navigation(&api_headers));

    let mut rejected_html = HeaderMap::new();
    rejected_html.insert(
        header::ACCEPT,
        HeaderValue::from_static("text/html;q=0, image/jpeg"),
    );
    assert!(!crate::media::is_document_navigation(&rejected_html));
}
