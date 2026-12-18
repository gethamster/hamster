//! A prototype shown inline in an internal channel where someone has no link still offers a
//! share link: the reply says who can share it, and its creator is nudged once.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
#[allow(unsafe_code)]
async fn postgres_inline_prototype_with_an_unlinked_person_offers_the_creators_share_link()
-> anyhow::Result<()> {
    use axum::{Json, Router, extract::Path, routing::post};

    let _lock = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
    let posts = Arc::new(AtomicUsize::new(0));
    let counted = posts.clone();
    let asker_posts = Arc::new(AtomicUsize::new(0));
    let asker_counted = asker_posts.clone();
    // An internal private channel: the app, the linked asker, and one person with no link. The
    // prototype's creator, Dana, is someone else.
    let app = Router::new().route(
        "/{method}",
        post(move |Path(method): Path<String>, body: String| {
            let counted = counted.clone();
            let asker_counted = asker_counted.clone();
            async move {
                Json(match method.as_str() {
                    "conversations.info" => json!({"ok": true, "channel": {"is_private": true}}),
                    "conversations.members" => {
                        json!({"ok": true, "members": ["UAPP", "U_OWNER", "U_GUEST"]})
                    }
                    "users.info" => json!({"ok": true, "user": {"is_bot": false}}),
                    "chat.postMessage" if body.contains("U_OWNER") => {
                        asker_counted.fetch_add(1, Ordering::SeqCst);
                        json!({"ok": true, "channel": "D_OWNER", "ts": "1.3"})
                    }
                    // Only the creator's own direct message counts.
                    "chat.postMessage" if body.contains("U_DANA") => {
                        counted.fetch_add(1, Ordering::SeqCst);
                        json!({"ok": true, "channel": "D_OWNER", "ts": "1.2"})
                    }
                    _ => json!({"ok": false, "error": "unknown_method"}),
                })
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // SAFETY: SLACK_API_URL_LOCK serializes every test that sets these process-wide settings.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &url);
        if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-share-offer-test-secret-0123456789",
            );
        }
    }

    let res = studio_db::test_util::isolated("chat_share_offer", |pool| async move {
        let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
        let owner = crate::system_mcp::events::tests::member(&state, "Owner").await?;
        let dana = crate::system_mcp::events::tests::member(&state, "Dana").await?;
        let install_id = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UAPP','token-ref',1)")
            .bind(install_id).bind(owner.org_id).execute(&pool).await?;
        let link = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OWNER',$3,$4)")
            .bind(link).bind(install_id).bind(owner.actor_id).bind(owner.id).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_DANA',$3,$4)")
            .bind(Uuid::new_v4()).bind(install_id).bind(dana.actor_id).bind(dana.id).execute(&pool).await?;
        let invocation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'conversation',true,$4)")
            .bind(invocation).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,'standalone-prototype')")
            .bind(invocation).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
        crate::media::tests::grant(&pool, owner.org_id, invocation, owner.actor_id, &["read"]).await;
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'C_INTERNAL','1.1',$2,$3,'ev','answered')")
            .bind(install_id).bind(link).bind(invocation).execute(&pool).await?;
        let media = Uuid::new_v4();
        sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at,expires_at) VALUES($1,$2,$3,$4,'html','text/html',10,repeat('a',64),'Pricing',jsonb_build_object('store','s3','key','k','version','v','sha256',repeat('a',64)),'ready',now(),now()+interval '1 hour')")
            .bind(media).bind(owner.org_id).bind(owner.project_id).bind(dana.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'conversation',$3,'chief',$4)")
            .bind(Uuid::new_v4()).bind(media).bind(invocation.to_string()).bind(owner.actor_id).execute(&pool).await?;

        let install = crate::chat::Install {
            id: install_id,
            provider: crate::chat::Provider::Slack,
            app_user_id: "UAPP".into(),
            token: "xoxb-test".into(),
            project_id: Some(owner.project_id),
            app_version: 1,
            managed: true,
        };
        assert_eq!(
            crate::chat::audience::may_inline_conversation(&state, &install, &owner, "C_INTERNAL", invocation).await,
            crate::chat::audience::ConversationInline { inline: true, unlinked_human: true },
            "the picture shows inline, and one person there has no link"
        );
        let result = json!({"media": [{"mediaId": media, "caption": "Pricing"}]});
        let section = media_section(&state, &install, &owner, "C_INTERNAL", invocation, chrono::Utc::now(), &result, None).await;
        // Only the creator may share it, so the hint names Dana, not Owner who asked.
        assert!(section.text.contains("Ask Dana for a share link"), "{}", section.text);
        assert_eq!(section.share_prototypes.len(), 1);
        assert!(section.share_prototypes[0].outside_readers);

        share_nudges(&state, &install, "C_INTERNAL", &section).await;
        assert_eq!(posts.load(Ordering::SeqCst), 1, "the prototype's creator is nudged once");
        assert_eq!(asker_posts.load(Ordering::SeqCst), 0, "the asker is not nudged");
        Ok(())
    })
    .await;
    server.abort();
    res
}

/// A Slack stub that refuses any message with a picture, as Slack does when it cannot fetch
/// one. `chat.update` without a picture answers `update`. Records each call as `method body`.
async fn post_refusing_pictures(
    stream: Option<streaming::Edit<'_>>,
    update: serde_json::Value,
) -> anyhow::Result<Vec<String>> {
    use axum::{Json, Router, extract::Path, routing::post};
    use std::sync::Mutex;

    let _lock = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let app = Router::new().route(
        "/{method}",
        post(move |Path(method): Path<String>, body: String| {
            let seen = seen.clone();
            let update = update.clone();
            async move {
                let refused = body.contains("image_url");
                seen.lock().unwrap().push(format!("{method} {body}"));
                Json(match method.as_str() {
                    _ if refused => {
                        json!({"ok": false, "error": "invalid_blocks", "errors": ["downloading image failed"]})
                    }
                    "conversations.replies" => json!({"ok": true, "messages": []}),
                    "chat.update" => update,
                    _ => {
                        json!({"ok": true, "channel": "C_INTERNAL", "ts": "1.2", "message": {"thread_ts": "1.1"}})
                    }
                })
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // SAFETY: SLACK_API_URL_LOCK serializes every test that sets this process-wide setting.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };

    let install = crate::chat::Install {
        id: Uuid::new_v4(),
        provider: crate::chat::Provider::Slack,
        app_user_id: "UAPP".into(),
        token: "xoxb-test".into(),
        project_id: None,
        app_version: super::super::slack::MANIFEST_VERSION_ACTIONS,
        managed: true,
    };
    let images = [crate::chat::media::Image {
        media_id: Some(Uuid::new_v4()),
        url: "http://localhost:31800/m/id/preview/1/sig".into(),
        caption: "Pricing".into(),
    }];
    let shares = [crate::chat::media::SharePrototypeButton {
        project_id: Uuid::new_v4(),
        media_id: Uuid::new_v4(),
        caption: "Pricing".into(),
        share_enabled: true,
        outside_readers: true,
    }];
    let posted = post_ask(
        &install,
        stream,
        "C_INTERNAL",
        "1.1",
        "Here it is.",
        &images,
        None,
        None,
        None,
        &shares,
    )
    .await;
    server.abort();
    posted?;
    let calls = calls.lock().unwrap().clone();
    Ok(calls)
}

fn methods(calls: &[String]) -> Vec<&str> {
    calls
        .iter()
        .map(|call| call.split(' ').next().unwrap_or_default())
        .collect()
}

/// Slack refuses a whole message when it cannot fetch one of its pictures. The reply is posted
/// again without the picture, so its buttons stay.
#[tokio::test]
#[allow(unsafe_code)]
async fn a_refused_picture_keeps_the_reply_buttons() -> anyhow::Result<()> {
    let calls = post_refusing_pictures(None, json!({"ok": true})).await?;
    assert_eq!(methods(&calls), ["chat.postMessage", "chat.postMessage"]);
    assert!(!calls[1].contains("image_url"), "{}", calls[1]);
    assert!(
        calls[1].contains("actions"),
        "the buttons stay: {}",
        calls[1]
    );
    Ok(())
}

/// A streamed reply whose picture Slack refuses is edited again without it.
#[tokio::test]
#[allow(unsafe_code)]
async fn a_refused_picture_in_a_streamed_reply_keeps_the_buttons() -> anyhow::Result<()> {
    let stream = streaming::Edit {
        ts: "1.5",
        conversation_url: None,
    };
    let calls = post_refusing_pictures(Some(stream), json!({"ok": true})).await?;
    assert_eq!(
        methods(&calls),
        ["conversations.replies", "chat.update", "chat.update"]
    );
    assert!(!calls[2].contains("image_url"), "{}", calls[2]);
    assert!(
        calls[2].contains("actions"),
        "the buttons stay: {}",
        calls[2]
    );
    Ok(())
}

/// When the streamed message is gone after a refused picture, the new post leaves the picture
/// out at once instead of being refused again.
#[tokio::test]
#[allow(unsafe_code)]
async fn a_gone_streamed_reply_posts_without_the_refused_picture() -> anyhow::Result<()> {
    let stream = streaming::Edit {
        ts: "1.5",
        conversation_url: None,
    };
    let gone = json!({"ok": false, "error": "message_not_found"});
    let calls = post_refusing_pictures(Some(stream), gone).await?;
    assert_eq!(
        methods(&calls),
        [
            "conversations.replies",
            "chat.update",
            "chat.update",
            "chat.postMessage"
        ]
    );
    assert!(!calls[3].contains("image_url"), "{}", calls[3]);
    assert!(
        calls[3].contains("actions"),
        "the buttons stay: {}",
        calls[3]
    );
    Ok(())
}
