//! Slack link unfurling (`link_shared` → `chat.unfurl`) for Hamster links.
//!
//! Phase 1 (Threads MVP): unfurls Hamster thread links (`/threads/{uuid}` and `/#thread={uuid}`)
//! using the shared 2-line [`super::thread_card::ThreadCard`] Block Kit layout with a left
//! accent color bar matching `StateTone`.
//!
//! Privacy is fail-closed (consistent with decisions `2adb7cca` and `faee83e1` §3.3):
//! - Link host must match this instance's `public_origin`, and the thread must belong to
//!   `install.org_id` (no cross-org unfurling).
//! - The sharer (`event.user`) must have a live `chat_links` + `agent_connections` link on
//!   `install.id` and `read` permission on the thread. Unlinked or unauthorized sharers are
//!   silently skipped.
//! - Outside a verified unshared 1:1 DM with the sharer, every human member of the channel must
//!   be linked and authorized (`audience::may_inline_in_project`, ≤50 members, private/MPIM only).
//!   Public channels, Slack Connect channels, and any check error fail closed.

use super::{Install, slack::LinkSharedEvent, thread_card::ThreadCard, thread_list};
use crate::{AppState, error::AppResult, media};
use serde_json::{Map, Value};
use std::collections::HashSet;
use uuid::Uuid;

/// Maximum deduplicated Hamster links unfurled from a single `link_shared` event.
const MAX_UNFURLS_PER_MESSAGE: usize = 5;

/// Extracts a thread UUID from a Hamster URL on `expected_host`.
///
/// Accepts both:
/// - Canonical path share URLs: `https://<host>/threads/<uuid>` (optional trailing slash/query)
/// - Hash-routed web URLs: `https://<host>/#thread=<uuid>` (optional extra fragment params)
pub(crate) fn parse_thread_url(raw_url: &str, expected_host: &str) -> Option<Uuid> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case(expected_host.trim()) {
        return None;
    }

    // 1. Canonical path form: /threads/{uuid}
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();
    if segments.len() == 2 && segments[0] == "threads" {
        return Uuid::parse_str(segments[1]).ok();
    }

    // 2. Hash-fragment form: /#thread={uuid}[&...]
    if segments.is_empty()
        && let Some(fragment) = parsed.fragment()
    {
        for (key, value) in url::form_urlencoded::parse(fragment.as_bytes()) {
            if key == "thread" {
                return Uuid::parse_str(value.trim()).ok();
            }
        }
    }

    None
}

/// Handles a queued Slack `link_shared` event. Returns `Ok(true)` when at least one link was
/// sent to `chat.unfurl`, or `Ok(false)` when all links were ignored or skipped.
pub(crate) async fn handle(
    state: &AppState,
    install: &Install,
    event: LinkSharedEvent,
) -> AppResult<bool> {
    let public_origin = super::public_origin(state);
    let Some(expected_host) = url::Url::parse(&public_origin)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
    else {
        return Ok(false);
    };

    // Deduplicate by exact URL string (preserving order) and cap per message.
    let mut seen = HashSet::new();
    let targets: Vec<(String, Uuid)> = event
        .links
        .into_iter()
        .filter(|url| seen.insert(url.clone()))
        .filter_map(|url| {
            let thread_id = parse_thread_url(&url, &expected_host)?;
            Some((url, thread_id))
        })
        .take(MAX_UNFURLS_PER_MESSAGE)
        .collect();
    if targets.is_empty() {
        return Ok(false);
    }

    // Resolve the install's organization so cross-org links never unfurl.
    let Some(install_org_id): Option<Uuid> = sqlx::query_scalar(
        "SELECT org_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };

    // Sharer must have a live link + active connection on this install.
    let Some(actor_id) = super::audience::linked_actor(state, install.id, &event.user).await?
    else {
        tracing::debug!(
            install = %install.id,
            channel = %event.channel,
            "skipping unfurl: sharer is not linked"
        );
        return Ok(false);
    };

    // Classify the channel once (DM vs closed private/MPIM vs ineligible public/shared).
    // Short-circuit immediately on ineligible channels or Slack API errors (fail closed).
    let channel_kind = match super::slack::classify_unfurl_channel(
        &install.token,
        &event.channel,
        &event.user,
    )
    .await
    {
        Ok(kind) => kind,
        Err(error) => {
            tracing::info!(
                %error,
                install = %install.id,
                channel = %event.channel,
                "skipping unfurl: could not verify channel type"
            );
            return Ok(false);
        }
    };
    if channel_kind == super::slack::UnfurlChannel::Ineligible {
        return Ok(false);
    }
    let is_direct_dm = channel_kind == super::slack::UnfurlChannel::DirectIm;

    let mut unfurls = Map::new();
    for (raw_url, thread_id) in targets {
        let Some(snapshot) = thread_list::load_thread_snapshot(&state.pool, thread_id).await?
        else {
            continue;
        };
        if snapshot.org_id != install_org_id {
            continue;
        }
        let target = media::TargetRef::Thread(thread_id);
        let sharer_reads = media::allows(
            state,
            actor_id,
            snapshot.org_id,
            snapshot.project_id,
            &target,
            media::Access::Read,
        )
        .await?;
        if !sharer_reads {
            continue;
        }
        if !is_direct_dm
            && !super::audience::may_inline_in_project(
                state,
                install,
                snapshot.org_id,
                snapshot.project_id,
                &event.channel,
                &[thread_id],
            )
            .await
        {
            continue;
        }

        // Keep `raw_url` as Slack's `unfurls` key, but render the card link with the canonical
        // Hamster URL so untrusted query strings or `|` characters can never break mrkdwn.
        let canonical_url = thread_list::thread_url_for_origin(&public_origin, thread_id);
        let card = ThreadCard::from_thread(
            &snapshot.title,
            &snapshot.effective_phase,
            &canonical_url,
            &snapshot.meta,
            Some(&public_origin),
        );
        unfurls.insert(raw_url, card.slack_unfurl_entry());
    }

    if unfurls.is_empty() {
        return Ok(false);
    }

    super::slack::api::unfurl(
        &install.token,
        &event.channel,
        &event.message_ts,
        Value::Object(unfurls),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_thread_url_accepts_canonical_and_hash_shapes() {
        let id = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let host = "foundry.tryhamster.dev";

        assert_eq!(
            parse_thread_url(&format!("https://{host}/threads/{id}"), host),
            Some(id)
        );
        assert_eq!(
            parse_thread_url(&format!("https://{host}/threads/{id}/"), host),
            Some(id)
        );
        assert_eq!(
            parse_thread_url(&format!("https://{host}/threads/{id}?utm=slack"), host),
            Some(id)
        );
        assert_eq!(
            parse_thread_url(&format!("https://{host}/#thread={id}"), host),
            Some(id)
        );
        assert_eq!(
            parse_thread_url(
                &format!("https://{host}/#thread={id}&message=11111111-2222-3333-4444-555555555555"),
                host
            ),
            Some(id)
        );
        // Case-insensitive host matching.
        assert_eq!(
            parse_thread_url(&format!("https://FOUNDRY.TRYHAMSTER.DEV/threads/{id}"), host),
            Some(id)
        );
    }

    #[test]
    fn parse_thread_url_rejects_other_hosts_paths_and_invalid_ids() {
        let id = Uuid::parse_str("63e03a8d-3ed2-4079-8e34-f91df3b53f2b").unwrap();
        let host = "foundry.tryhamster.dev";

        assert_eq!(
            parse_thread_url(&format!("https://other.tryhamster.dev/threads/{id}"), host),
            None
        );
        assert_eq!(
            parse_thread_url("https://foundry.tryhamster.dev/threads/not-a-uuid", host),
            None
        );
        assert_eq!(
            parse_thread_url("https://foundry.tryhamster.dev/#thread=not-a-uuid", host),
            None
        );
        assert_eq!(
            parse_thread_url(
                &format!("https://{host}/#knowledge&project={id}&doc={id}"),
                host
            ),
            None
        );
        assert_eq!(
            parse_thread_url(&format!("https://{host}/threads/{id}/extra"), host),
            None
        );
        assert_eq!(
            parse_thread_url(&format!("ftp://{host}/threads/{id}"), host),
            None
        );
        assert_eq!(
            parse_thread_url(&format!("https://user:pass@{host}/threads/{id}"), host),
            None
        );
        assert_eq!(parse_thread_url("not a url", host), None);
    }

    // ── Postgres + mock-Slack integration tests ──────────────────────────────────────────────

    use axum::{Json, Router, extract::Path, routing::post};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    async fn stub_slack_unfurl() -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().route(
            "/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let recorded = recorded.clone();
                async move {
                    let parsed: Value = serde_json::from_str(&body)
                        .unwrap_or_else(|_| Value::String(body.clone()));
                    recorded.lock().unwrap().push((method.clone(), parsed));
                    let response = match method.as_str() {
                        "conversations.info" => {
                            if body.contains("D_OWNER") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "D_OWNER",
                                        "is_im": true,
                                        "user": "U_OWNER",
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_PRIV_OK") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_PRIV_OK",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_PRIV_UNLINKED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_PRIV_UNLINKED",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else if body.contains("G_EXT_SHARED") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "G_EXT_SHARED",
                                        "is_private": true,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": true
                                    }
                                })
                            } else if body.contains("D_OTHER_USER") {
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "D_OTHER_USER",
                                        "is_im": true,
                                        "user": "U_SOMEONE_ELSE",
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            } else {
                                // C_PUBLIC
                                json!({
                                    "ok": true,
                                    "channel": {
                                        "id": "C_PUBLIC",
                                        "is_private": false,
                                        "is_im": false,
                                        "is_shared": false,
                                        "is_ext_shared": false
                                    }
                                })
                            }
                        }
                        "conversations.members" => {
                            if body.contains("G_PRIV_OK") {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER"]})
                            } else if body.contains("G_PRIV_UNLINKED") {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER", "U_STRANGER"]})
                            } else {
                                json!({"ok": true, "members": ["UBOT", "U_OWNER"]})
                            }
                        }
                        "users.info" => {
                            let is_bot = body.contains("UBOT");
                            json!({"ok": true, "user": {"is_bot": is_bot}})
                        }
                        "chat.unfurl" => json!({"ok": true}),
                        _ => json!({"ok": true}),
                    };
                    Json(response)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("stub bind");
        let url = format!("http://{}", listener.local_addr().expect("stub addr"));
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("stub slack");
        });
        (url, calls)
    }

    async fn unfurl_test_state(pool: sqlx::PgPool, public_origin: &str) -> AppState {
        AppState {
            pool: pool.clone(),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse().expect("bind"),
                database_url: "test-only".into(),
                public_origin: public_origin.into(),
                web_dir: "/nonexistent".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: Some("slack-unfurl-test".into()),
                installation: "slack-unfurl-test".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: Arc::new(crate::authz::Authorization::new(pool).await.expect("authz")),
        }
    }

    async fn seed_thread(
        pool: &sqlx::PgPool,
        org: Uuid,
        project: Uuid,
        creator: Uuid,
        title: &str,
        phase: &str,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
             VALUES($1,$2,$3,$3,'thread','{}',$4)",
        )
        .bind(id)
        .bind(org)
        .bind(project)
        .bind(creator)
        .execute(pool)
        .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,$2,'Brief',$3)")
            .bind(id)
            .bind(title)
            .bind(phase)
            .execute(pool)
            .await?;
        Ok(id)
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn slack_unfurl_postgres_integration_suite() -> anyhow::Result<()> {
        let (slack_url, calls) = stub_slack_unfurl().await;
        let origin = "https://foundry.tryhamster.dev";
        // SAFETY: ignored test runs isolated in its own process or serialized with --test-threads=1.
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &slack_url);
            std::env::set_var("STUDIO_CHAT_PUBLIC_ORIGIN", origin);
        }

        let result = studio_db::test_util::isolated("slack_unfurl_suite", |pool| {
            let calls = calls.clone();
            async move {
                let state = unfurl_test_state(pool.clone(), origin).await;

                // Primary org + owner + project + thread
                let owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Edwin Chow')")
                    .bind(owner)
                    .bind(format!("{owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let org = state.authz.bootstrap_org(owner).await?;
                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System',$3)")
                    .bind(project)
                    .bind(org)
                    .bind(format!("system-{project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
                let thread_id =
                    seed_thread(&pool, org, project, owner, "Slack link unfurling", "building")
                        .await?;

                // Second org + thread (for cross-org check)
                let other_owner = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Other Owner')")
                    .bind(other_owner)
                    .bind(format!("{other_owner}@example.test"))
                    .execute(&pool)
                    .await?;
                let other_org = Uuid::new_v4();
                sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other Org',$2)")
                    .bind(other_org)
                    .bind(format!("other-{other_org}"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
                    .bind(other_org)
                    .bind(other_owner)
                    .execute(&pool)
                    .await?;
                assert_ne!(org, other_org);
                let other_project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Secret',$3)")
                    .bind(other_project)
                    .bind(other_org)
                    .bind(format!("secret-{other_project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) \
                     VALUES($1,$2,$1,$2,'project','{}',$3)",
                )
                .bind(other_project)
                .bind(other_org)
                .bind(other_owner)
                .execute(&pool)
                .await?;
                let other_thread = seed_thread(
                    &pool,
                    other_org,
                    other_project,
                    other_owner,
                    "Cross-org secret",
                    "building",
                )
                .await?;

                let install_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) \
                     VALUES($1,$2,'slack','T1','UBOT','ref-1',11,$3)",
                )
                .bind(install_id)
                .bind(org)
                .bind(project)
                .execute(&pool)
                .await?;

                let conn_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'slack','Edwin Slack','hash-1',now() + interval '1 day')",
                )
                .bind(conn_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,'U_OWNER',$3,$4)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(owner)
                .bind(conn_id)
                .execute(&pool)
                .await?;

                let install = Install {
                    id: install_id,
                    provider: super::super::Provider::Slack,
                    app_user_id: "UBOT".into(),
                    token: "xoxb-test".into(),
                    project_id: Some(project),
                    app_version: super::super::slack::MANIFEST_VERSION_UNFURL,
                };

                let path_url = format!("{origin}/threads/{thread_id}");
                let hash_url = format!("{origin}/#thread={thread_id}");
                let cross_org_url = format!("{origin}/threads/{other_thread}");
                let missing_url = format!("{origin}/threads/{}", Uuid::new_v4());

                let unfurl_calls = |calls: &Arc<Mutex<Vec<(String, Value)>>>| -> Vec<Value> {
                    calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(m, _)| m == "chat.unfurl")
                        .map(|(_, body)| body.clone())
                        .collect()
                };

                // 1. Authorized sharer in DM (both canonical /threads/{id} and #thread={id})
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.1".into(),
                        links: vec![path_url.clone(), hash_url.clone()],
                    },
                )
                .await?;
                assert!(ok, "DM unfurl should succeed");
                let sent = unfurl_calls(&calls);
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0]["channel"], "D_OWNER");
                assert_eq!(sent[0]["ts"], "100.1");
                assert_eq!(sent[0]["unfurls"][&path_url]["color"], "#74716E");
                assert_eq!(
                    sent[0]["unfurls"][&path_url]["blocks"][0]["text"]["text"],
                    format!("*<{hash_url}|Slack link unfurling>*")
                );
                assert!(sent[0]["unfurls"].get(&hash_url).is_some());

                // 2. Authorized sharer in private channel where all members are linked & authorized
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "G_PRIV_OK".into(),
                        message_ts: "100.2".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(ok, "checked private channel unfurl should succeed");
                assert_eq!(unfurl_calls(&calls).len(), 1);

                // 3. Private channel with 1 unlinked member → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "G_PRIV_UNLINKED".into(),
                        message_ts: "100.3".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "private channel with unlinked user must fail closed");
                assert!(unfurl_calls(&calls).is_empty());

                // 4. Public channel → skip (fail closed)
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "C_PUBLIC".into(),
                        message_ts: "100.4".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "public channel must fail closed");
                assert!(unfurl_calls(&calls).is_empty());

                // 5. Cross-org thread URL → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.5".into(),
                        links: vec![cross_org_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "cross-org thread must never unfurl");
                assert!(unfurl_calls(&calls).is_empty());

                // 6. Deleted / nonexistent thread UUID → skip
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.6".into(),
                        links: vec![missing_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "missing thread must skip cleanly");
                assert!(unfurl_calls(&calls).is_empty());

                // 7. Message with 2 links (1 authorized, 1 cross-org) → single chat.unfurl with only authorized link
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.7".into(),
                        links: vec![path_url.clone(), cross_org_url.clone()],
                    },
                )
                .await?;
                assert!(ok, "partial-auth message should unfurl authorized link only");
                let sent = unfurl_calls(&calls);
                assert_eq!(sent.len(), 1);
                let map = sent[0]["unfurls"].as_object().unwrap();
                assert_eq!(map.len(), 1);
                assert!(map.contains_key(&path_url));
                assert!(!map.contains_key(&cross_org_url));

                // 8. Duplicate event_id replay in chat_events → inserted once
                let event_envelope = json!({
                    "type": "event_callback",
                    "event_id": "Ev_UNFURL_DEDUPE",
                    "event": {
                        "type": "link_shared",
                        "user": "U_OWNER",
                        "channel": "D_OWNER",
                        "message_ts": "100.8",
                        "links": [{"domain": "foundry.tryhamster.dev", "url": path_url}]
                    }
                });
                let first = sqlx::query(
                    "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'Ev_UNFURL_DEDUPE',$2) ON CONFLICT DO NOTHING",
                )
                .bind(install_id)
                .bind(&event_envelope)
                .execute(&pool)
                .await?;
                let second = sqlx::query(
                    "INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'Ev_UNFURL_DEDUPE',$2) ON CONFLICT DO NOTHING",
                )
                .bind(install_id)
                .bind(&event_envelope)
                .execute(&pool)
                .await?;
                assert_eq!(first.rows_affected(), 1);
                assert_eq!(second.rows_affected(), 0);

                // 9. Unlinked sharer → silently skipped
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_UNLINKED".into(),
                        channel: "D_OWNER".into(),
                        message_ts: "100.9".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "unlinked sharer must skip silently");
                assert!(unfurl_calls(&calls).is_empty());

                // 10. Slack Connect private channel (is_ext_shared) → fail closed
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "G_EXT_SHARED".into(),
                        message_ts: "100.10".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "Slack Connect private channel must fail closed");
                assert!(unfurl_calls(&calls).is_empty());

                // 11. DM user mismatch (channel.user != event.user) → fail closed
                calls.lock().unwrap().clear();
                let ok = handle(
                    &state,
                    &install,
                    LinkSharedEvent {
                        user: "U_OWNER".into(),
                        channel: "D_OTHER_USER".into(),
                        message_ts: "100.11".into(),
                        links: vec![path_url.clone()],
                    },
                )
                .await?;
                assert!(!ok, "DM belonging to a different user must fail closed");
                assert!(unfurl_calls(&calls).is_empty());

                Ok::<_, anyhow::Error>(())
            }
        })
        .await;

        unsafe {
            std::env::remove_var("STUDIO_SLACK_API_URL");
            std::env::remove_var("STUDIO_CHAT_PUBLIC_ORIGIN");
        }
        result
    }
}
