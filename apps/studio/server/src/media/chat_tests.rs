//! Media in chat posts (build step 9) against Postgres and the object store: what a shared
//! conversation and a private one get, and what a member who cannot read the thread gets.
use super::*;
use crate::chat::media::Reach::{Member, Readers, Shared};

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chat_posts_carry_captions_and_sign_in_links_and_member_links_only_in_private()
-> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-chat-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_chat", |pool| async move {
        let (owner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Uploader'),($2,'Reviewer'),($3,'Outsider')")
            .bind(owner).bind(reader).bind(outsider).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org).bind(reader).bind(outsider).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, project, reader, &["read"]).await;
        let connect = |member: Uuid| {
            let pool = pool.clone();
            async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
                    .bind(id).bind(member).bind(org).bind(project).execute(&pool).await?;
                anyhow::Ok(crate::agent_access::Grant { id, actor_id: member, org_id: org, project_id: project, client_id: "slack".into() })
            }
        };
        let (as_reader, as_outsider) = (connect(reader).await?, connect(outsider).await?);

        let mut items = Vec::new();
        for (index, caption) in ["First [state]", "Second", "Third", "Fourth", "Fifth after the fix"].into_iter().enumerate() {
            let shot = png(320 + index as u32, 200);
            let mut fresh = new(org, project, owner, &shot, "image/png", vec![on(thread_id)]);
            fresh.caption = caption.into();
            let item = create(&state, fresh).await?;
            items.push(finish(&state, item.id, owner, shot).await?.id);
        }
        // Still uploading: never listed.
        let pending = png(10, 10);
        create(&state, new(org, project, owner, &pending, "image/png", vec![on(thread_id)])).await?;

        // A shared conversation: captions and sign-in links, newest first, no member link.
        let shared = crate::chat::media::section(&state, &as_reader, &[thread_id], Shared).await?.expect("the reader sees the thread's media");
        assert!(shared.images.is_empty(), "no image where others read: {shared:?}");
        let shared = shared.text;
        assert!(shared.contains("(sign in to Hamster to open):"), "{shared}");
        assert!(shared.contains(&format!("• [Fifth after the fix](http://localhost/api/v1/media/{})", items[4])), "{shared}");
        assert!(!shared.contains(&items[0].to_string()), "only the newest four: {shared}");
        assert!(shared.contains(&format!("• 1 more on the thread: http://localhost/threads/{thread_id}")), "{shared}");
        assert!(!shared.contains("/m/") && !shared.contains("private link, 24h"), "no member link where others read: {shared}");
        assert!(!shared.contains("The plan picker"), "an unfinished upload is not listed: {shared}");

        // A private conversation with the linked member: each item gets a single private link (no raw /api/v1/media/).
        let private = crate::chat::media::section(&state, &as_reader, &[thread_id], Member).await?.unwrap();
        // Inline images: the newest four, each from the member's own preview link, captioned.
        assert_eq!(private.images.len(), 4, "{private:?}");
        assert_eq!(private.images[0].caption, "Fifth after the fix");
        assert!(private.images[0].url.contains(&format!("/m/{}/preview/", items[4])), "{private:?}");
        let private = private.text;
        assert!(!private.contains("(sign in to Hamster to open)"), "{private}");
        assert!(private.contains(&format!("• [Fifth after the fix](http://localhost/m/{}/original/", items[4])), "{private}");
        assert!(private.contains(" · private link, 24h"), "{private}");
        assert!(!private.contains("/api/v1/media/"), "private DM must not emit raw /api/v1/media/ link: {private}");
        assert!(!private.contains("your link"), "legacy copy removed: {private}");
        assert!(!private.contains("All of it on the thread"), "{private}");
        let links: i64 = sqlx::query_scalar("SELECT count(*) FROM media_links WHERE member_id=$1 AND grant_id=$2").bind(reader).bind(as_reader.id).fetch_one(&pool).await?;
        assert!(links >= 4, "links are issued to the member's connection: {links}");

        // A member who cannot read the thread gets nothing, not even captions.
        assert_eq!(crate::chat::media::section(&state, &as_outsider, &[thread_id], Member).await?, None);
        // A shared conversation where everyone reads the thread: images, but no private link.
        let readers = crate::chat::media::section(&state, &as_reader, &[thread_id], Readers).await?.unwrap();
        assert_eq!(readers.images.len(), 4, "{readers:?}");
        assert!(!readers.text.contains("private link, 24h") && !readers.text.contains("/m/"), "{}", readers.text);
        assert_eq!(crate::chat::media::section(&state, &as_outsider, &[thread_id], Readers).await?, None);
        // A thread with no media adds nothing.
        let empty = thread(&pool, org, project, owner).await;
        assert_eq!(crate::chat::media::section(&state, &as_reader, &[empty], Shared).await?, None);
        Ok(())
    })
    .await
}

/// A stand-in for Slack's Web API: each method answers from `answers` by method name and
/// channel or user, and anything unknown is refused.
async fn slack_stub(answers: serde_json::Value) -> anyhow::Result<String> {
    use axum::{Form, Json, Router, extract::Path, routing::post};
    use std::collections::HashMap;
    let app = Router::new().route(
        "/{method}",
        post(
            move |Path(method): Path<String>, Form(form): Form<HashMap<String, String>>| {
                let answers = answers.clone();
                async move {
                    let key = form
                        .get("channel")
                        .or(form.get("user"))
                        .cloned()
                        .unwrap_or_default();
                    let answer = answers[&method][&key].clone();
                    Json(if answer.is_null() {
                        serde_json::json!({"ok": false, "error": "channel_not_found"})
                    } else {
                        answer
                    })
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://{address}"))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_inline_media_in_a_shared_conversation_only_when_every_person_reads_the_thread()
-> anyhow::Result<()> {
    use crate::chat::audience::may_inline;
    use serde_json::json;
    let ok = |members: &[&str]| json!({"ok": true, "members": members, "response_metadata": {"next_cursor": ""}});
    let private = json!({"ok": true, "channel": {"is_private": true}});
    let many: Vec<String> = (0..=crate::chat::audience::MAX_MEMBERS)
        .map(|i| format!("UBOT{i}"))
        .collect();
    let base = slack_stub(json!({
        "conversations.info": {
            "GALL": private, "GBOT": private, "GSTRANGER": private, "GOUTSIDER": private,
            "GREVOKED": private, "GERROR": private, "GMANY": private,
            "CPUBLIC": {"ok": true, "channel": {"is_private": false}},
            "GCONNECT": {"ok": true, "channel": {"is_private": true, "is_ext_shared": true}},
            "GCONNECTX": {"ok": true, "channel": {"is_private": true, "is_ext_shared": true}},
            "GPENDING": {"ok": true, "channel": {"is_private": true, "is_pending_ext_shared": true}},
        },
        "conversations.members": {
            "GALL": ok(&["UAPP", "UREADER"]),
            "GBOT": ok(&["UAPP", "UREADER", "UOTHERBOT", "USLACKBOT"]),
            "GSTRANGER": ok(&["UAPP", "UREADER", "USTRANGER"]),
            "GOUTSIDER": ok(&["UAPP", "UREADER", "UOUTSIDER"]),
            "GREVOKED": ok(&["UAPP", "UREVOKED"]),
            "GERROR": {"ok": false, "error": "missing_scope"},
            "GMANY": {"ok": true, "members": many, "response_metadata": {"next_cursor": ""}},
            "CPUBLIC": ok(&["UAPP", "UREADER"]),
            "GCONNECT": ok(&["UAPP", "UREADER"]),
            "GCONNECTX": ok(&["UAPP", "UREADER", "UEXTERNAL"]),
            "GPENDING": ok(&["UAPP", "UREADER"]),
        },
        "users.info": {
            "UOTHERBOT": {"ok": true, "user": {"id": "UOTHERBOT", "is_bot": true}},
            "USTRANGER": {"ok": true, "user": {"id": "USTRANGER", "is_bot": false}},
            "UREVOKED": {"ok": true, "user": {"id": "UREVOKED", "is_bot": false}},
            "UEXTERNAL": {"ok": true, "user": {"id": "UEXTERNAL", "is_bot": false, "team_id": "T2"}},
        },
    }))
    .await?;
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base) };
    studio_db::test_util::isolated("media_chat_audience", |pool| async move {
        let (owner, reader, outsider, revoked) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner'),($2,'Reader'),($3,'Outsider'),($4,'Revoked')")
            .bind(owner).bind(reader).bind(outsider).bind(revoked).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3),($1,$4)")
            .bind(org).bind(reader).bind(outsider).bind(revoked).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, project, reader, &["read"]).await;
        grant(&pool, org, project, revoked, &["read"]).await;
        let install_id = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UAPP','token-ref',6,$3)")
            .bind(install_id).bind(org).bind(project).execute(&pool).await?;
        // Each person's link to their member, through their own connection.
        let link = |user: &'static str, member: Uuid, ended: bool| {
            let pool = pool.clone();
            async move {
                let connection = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
                    .bind(connection).bind(member).bind(org).bind(project).execute(&pool).await?;
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id,revoked_at) VALUES($1,$2,$3,$4,$5,CASE WHEN $6 THEN now() END)")
                    .bind(Uuid::new_v4()).bind(install_id).bind(user).bind(member).bind(connection).bind(ended).execute(&pool).await?;
                anyhow::Ok(crate::agent_access::Grant { id: connection, actor_id: member, org_id: org, project_id: project, client_id: "slack".into() })
            }
        };
        let asker = link("UREADER", reader, false).await?;
        link("UOUTSIDER", outsider, false).await?;
        link("UREVOKED", revoked, true).await?;
        let install = crate::chat::Install {
            id: install_id,
            provider: crate::chat::Provider::Slack,
            app_user_id: "UAPP".into(),
            token: "xoxb-test".into(),
            project_id: Some(project),
            app_version: 6,
            managed: true,
        };
        let inline = |conversation: &'static str| {
            let (state, install, asker) = (state.clone(), &install, asker.clone());
            async move { may_inline(&state, install, &asker, conversation, &[thread_id]).await }
        };
        assert!(inline("GALL").await, "every person is a member who reads the thread");
        assert!(inline("GBOT").await, "bots are not people");
        assert!(!inline("GSTRANGER").await, "a person with no link");
        assert!(!inline("GOUTSIDER").await, "a linked member who cannot read the thread");
        assert!(!inline("GREVOKED").await, "a person whose link ended");
        assert!(!inline("GERROR").await, "Slack refused the member list (an older app)");
        assert!(!inline("GUNKNOWN").await, "Slack does not know the conversation");
        assert!(!inline("GMANY").await, "more members than the check reads");
        assert!(!inline("CPUBLIC").await, "anyone in the workspace can read a public channel");
        // A private channel shared with another organization follows the same rule as our own.
        assert!(inline("GCONNECT").await, "shared, and everyone reads the thread");
        assert!(!inline("GCONNECTX").await, "shared, with an unlinked person from the other organization");
        assert!(!inline("GPENDING").await, "a pending Slack Connect invite keeps links");
        Ok(())
    })
    .await
}

/// Feature faee83e1 section 3.3: Chief's reads for an ask started in a shared conversation stay
/// within what everyone there may read, whoever speaks. Runs the worker's narrowing, the native
/// context's widening of the audience and the read check Chief's thread reads go through.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL"]
async fn postgres_chief_reads_in_a_shared_conversation_stay_within_what_everyone_there_reads()
-> anyhow::Result<()> {
    use crate::chat::audience::readers;
    use serde_json::json;
    let ok = |members: &[&str]| json!({"ok": true, "members": members, "response_metadata": {"next_cursor": ""}});
    let private = json!({"ok": true, "channel": {"is_private": true}});
    let base = slack_stub(json!({
        "conversations.info": {
            "GMIXED": private, "GREADERS": private, "GSTRANGER": private,
            "CPUBLIC": {"ok": true, "channel": {"is_private": false}},
        },
        "conversations.members": {
            "GMIXED": ok(&["UAPP", "UREADER", "UOUTSIDER"]),
            "GREADERS": ok(&["UAPP", "UREADER", "UOWNER"]),
            "GSTRANGER": ok(&["UAPP", "UREADER", "USTRANGER"]),
            "CPUBLIC": ok(&["UAPP", "UREADER"]),
        },
        "users.info": {
            "USTRANGER": {"ok": true, "user": {"id": "USTRANGER", "is_bot": false}},
        },
    }))
    .await?;
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base) };
    studio_db::test_util::isolated("chat_ask_audience", |pool| async move {
        let (owner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner'),($2,'Reader'),($3,'Outsider')")
            .bind(owner).bind(reader).bind(outsider).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org).bind(reader).bind(outsider).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Chat','chat')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        // The speaker reads the thread; the outsider, a member with no access, does not.
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, project, reader, &["read"]).await;
        let install_id = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UAPP','token-ref',6,$3)")
            .bind(install_id).bind(org).bind(project).execute(&pool).await?;
        let link = |user: &'static str, member: Uuid| {
            let pool = pool.clone();
            async move {
                let connection = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
                    .bind(connection).bind(member).bind(org).bind(project).execute(&pool).await?;
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(Uuid::new_v4()).bind(install_id).bind(user).bind(member).bind(connection).execute(&pool).await?;
                anyhow::Ok(crate::agent_access::Grant { id: connection, actor_id: member, org_id: org, project_id: project, client_id: "slack".into() })
            }
        };
        let speaker = link("UREADER", reader).await?;
        link("UOUTSIDER", outsider).await?;
        link("UOWNER", owner).await?;
        let install = crate::chat::Install {
            id: install_id,
            provider: crate::chat::Provider::Slack,
            app_user_id: "UAPP".into(),
            token: "xoxb-test".into(),
            project_id: Some(project),
            app_version: 6,
            managed: true,
        };
        let sorted = |mut ids: Vec<Uuid>| {
            ids.sort_unstable();
            ids
        };

        // Who bounds the reads: the linked members, or the project's readers when that is unknown.
        assert_eq!(readers(&state, &install, org, project, "GMIXED").await?, sorted(vec![reader, outsider]));
        assert_eq!(readers(&state, &install, org, project, "GREADERS").await?, sorted(vec![owner, reader]));
        for unknown in ["GSTRANGER", "CPUBLIC", "GUNKNOWN"] {
            let floor = readers(&state, &install, org, project, unknown).await?;
            assert!(floor.contains(&reader) && !floor.contains(&outsider), "{unknown}: {floor:?}");
        }

        // End to end: the worker narrows the ask, Chief's context for its conversation carries
        // the audience, and a thread read the outsider may not make is refused.
        for (conversation, reads) in [
            ("GMIXED", false), // a wide-access speaker in a mixed channel
            ("GREADERS", true), // every person there reads the thread
            ("D0DIRECT", true), // a direct message keeps the speaker's reach
            ("GSTRANGER", true), // an unlinked person: what every project reader may read
            ("GUNKNOWN", true), // unknown audience: the same floor, never the speaker's reach
        ] {
            let key = format!("chat:{conversation}");
            crate::chat::worker::narrow(&state, &install, &speaker, conversation, &key, project).await?;
            let creation = crate::integrations::external_agents::ask_creation_operation(project, &key)?;
            let stored: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_ask_audiences WHERE creation_operation=$1)")
                .bind(&creation).fetch_one(&pool).await?;
            assert_eq!(stored, !conversation.starts_with('D'), "{conversation}: audience on record");
            let ask = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
                .bind(ask).bind(org).bind(project).bind(reader).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,'system-agent')")
                .bind(ask).bind(org).bind(project).bind(reader).bind(&creation).execute(&pool).await?;
            let mut context = crate::intelligence::browser_context(&state, reader, org, None).await?;
            crate::intelligence::chat_audience(&state, &mut context, ask).await?;
            let read = crate::intelligence::workspace::audience_read(&state, &context, thread_id).await;
            assert_eq!(read.is_ok(), reads, "{conversation}: {read:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_handoff_excludes_prior_conversation_media_same_and_cross_project()
-> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-chat-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_chat_handoff", |pool| async move {
        let owner = Uuid::new_v4();
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        tx.commit().await?;

        let project_a = Uuid::new_v4();
        let project_b = Uuid::new_v4();
        for (project, name, slug) in [
            (project_a, "Alpha", "alpha"),
            (project_b, "Beta", "beta"),
        ] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                .bind(project)
                .bind(org)
                .bind(name)
                .bind(slug)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
        }

        let connect = |project: Uuid| {
            let pool = pool.clone();
            async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
                    .bind(id)
                    .bind(owner)
                    .bind(org)
                    .bind(project)
                    .execute(&pool)
                    .await?;
                anyhow::Ok(crate::agent_access::Grant {
                    id,
                    actor_id: owner,
                    org_id: org,
                    project_id: project,
                    client_id: "slack".into(),
                })
            }
        };
        let grant_a = connect(project_a).await?;
        let grant_b = connect(project_b).await?;

        let invocation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
            .bind(invocation)
            .bind(org)
            .bind(project_a)
            .bind(owner)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,'handoff-test','system-agent')")
            .bind(invocation)
            .bind(org)
            .bind(project_a)
            .bind(owner)
            .execute(&pool)
            .await?;
        grant(&pool, org, invocation, owner, &["read", "comment"]).await;

        // Turn 1: create an HTML prototype + poster attached to conversation:<invocation>.
        let poster_bytes = png(320, 200);
        let mut poster_new = new(org, project_a, owner, &poster_bytes, "image/png", vec![]);
        poster_new.caption = "Prototype poster".into();
        let poster_item = create(&state, poster_new).await?;
        let poster = finish(&state, poster_item.id, owner, poster_bytes).await?;

        let html_bytes = b"<!doctype html><html><body><h1>Demo Prototype</h1></body></html>".to_vec();
        let mut proto_new = new(
            org,
            project_a,
            owner,
            &html_bytes,
            "text/html",
            vec![Target::new(
                TargetRef::Conversation(invocation),
                Source::Upload,
            )],
        );
        proto_new.caption = "Turn 1 interactive prototype".into();
        proto_new.poster = Some(poster.id);
        let proto_item = create(&state, proto_new).await?;
        let proto = finish(&state, proto_item.id, owner, html_bytes).await?;

        // Backdate Turn 1 attachment so Turn 2 starts strictly after it.
        let turn2_started_at = chrono::Utc::now();
        sqlx::query(
            "UPDATE media_attachments
             SET attached_at = $1
             WHERE target_kind = 'conversation' AND target_id = $2 AND media_id = $3",
        )
        .bind(turn2_started_at - chrono::Duration::seconds(30))
        .bind(invocation.to_string())
        .bind(proto.id)
        .execute(&pool)
        .await?;

        // Turn 2a: same-project record-only thread handoff.
        let same_thread = thread(&pool, org, project_a, owner).await;
        attach(&state, owner, proto.id, on(same_thread)).await?;
        let excluded_same = crate::chat::worker::prior_conversation_media_ids(
            &state,
            invocation,
            turn2_started_at,
            &[same_thread],
        )
        .await;
        assert!(excluded_same.contains(&proto.id));
        assert_eq!(
            crate::chat::media::section_excluding(
                &state,
                &grant_a,
                &[same_thread],
                Member,
                &excluded_same
            )
            .await?,
            None,
            "same-project handoff must suppress already-shown prototype and duplicate poster"
        );

        // Turn 2b: cross-project record-only thread handoff via copy_for_thread.
        let cross_thread = thread(&pool, org, project_b, owner).await;
        let copied_id = copy_for_thread(
            &state,
            owner,
            project_b,
            cross_thread,
            &proto,
            Source::Upload,
        )
        .await?;
        assert_eq!(copied_id, store::thread_copy_id(cross_thread, proto.id));
        let excluded_cross = crate::chat::worker::prior_conversation_media_ids(
            &state,
            invocation,
            turn2_started_at,
            &[cross_thread],
        )
        .await;
        assert!(excluded_cross.contains(&copied_id));
        assert_eq!(
            crate::chat::media::section_excluding(
                &state,
                &grant_b,
                &[cross_thread],
                Member,
                &excluded_cross
            )
            .await?,
            None,
            "cross-project handoff must suppress deterministically copied prototype and duplicate poster"
        );

        // Explicit media request (exclude = &[]) still renders cleanly with 1-link private format
        // and no raw /api/v1/media/ or "All of it on the thread".
        let explicit = crate::chat::media::section_excluding(
            &state,
            &grant_a,
            &[same_thread],
            Member,
            &[],
        )
        .await?
        .expect("explicit media request shows the handed-off prototype");
        assert_eq!(explicit.images.len(), 1);
        assert!(explicit.text.contains("· private link, 24h"), "{}", explicit.text);
        assert!(!explicit.text.contains("/api/v1/media/"), "{}", explicit.text);
        assert!(!explicit.text.contains("All of it on the thread"), "{}", explicit.text);
        assert!(!explicit.text.contains("(sign in to Hamster to open)"), "{}", explicit.text);

        // Same-turn prototype (attached_at >= turn2_started_at) is NOT excluded.
        let same_turn_html = b"<!doctype html><html><body><h1>Turn 2 Prototype</h1></body></html>".to_vec();
        let mut turn2_new = new(
            org,
            project_a,
            owner,
            &same_turn_html,
            "text/html",
            vec![
                Target::new(TargetRef::Conversation(invocation), Source::Upload),
                on(same_thread),
            ],
        );
        turn2_new.caption = "Turn 2 fresh prototype".into();
        turn2_new.poster = Some(poster.id);
        let turn2_item = create(&state, turn2_new).await?;
        let turn2_proto = finish(&state, turn2_item.id, owner, same_turn_html).await?;
        sqlx::query(
            "UPDATE media_attachments
             SET attached_at = $1
             WHERE target_kind = 'conversation' AND target_id = $2 AND media_id = $3",
        )
        .bind(turn2_started_at + chrono::Duration::seconds(5))
        .bind(invocation.to_string())
        .bind(turn2_proto.id)
        .execute(&pool)
        .await?;

        let excluded_turn2 = crate::chat::worker::prior_conversation_media_ids(
            &state,
            invocation,
            turn2_started_at,
            &[same_thread],
        )
        .await;
        assert!(excluded_turn2.contains(&proto.id));
        assert!(!excluded_turn2.contains(&turn2_proto.id));
        let fresh_section = crate::chat::media::section_excluding(
            &state,
            &grant_a,
            &[same_thread],
            Member,
            &excluded_turn2,
        )
        .await?
        .expect("same-turn prototype must still render");
        assert_eq!(fresh_section.images.len(), 1);
        assert!(fresh_section.text.contains("Turn 2 fresh prototype"), "{}", fresh_section.text);
        assert!(!fresh_section.text.contains("Turn 1 interactive prototype"), "{}", fresh_section.text);
        assert!(fresh_section.text.contains("· private link, 24h"), "{}", fresh_section.text);
        assert!(!fresh_section.text.contains("/api/v1/media/"), "{}", fresh_section.text);
        assert!(!fresh_section.text.contains("All of it on the thread"), "{}", fresh_section.text);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_shared_slack_channel_prototype_acl() -> anyhow::Result<()> {
    use axum::http::StatusCode;
    studio_db::test_util::isolated("media_shared_slack_acl", |pool| async move {
        let (prompter, teammate, outsider, suspended) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO users(id,name) VALUES($1,'Prompter'),($2,'Teammate'),($3,'Outsider'),($4,'Suspended')",
        )
        .bind(prompter)
        .bind(teammate)
        .bind(outsider)
        .bind(suspended)
        .execute(&mut *tx)
        .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, prompter).await?;
        sqlx::query(
            "INSERT INTO memberships(org_id,user_id,active,suspended_at)
             VALUES($1,$2,true,NULL),($1,$3,true,NULL),($1,$4,true,now())",
        )
        .bind(org)
        .bind(teammate)
        .bind(outsider)
        .bind(suspended)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Shared Proto','shared-proto')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id)
             VALUES($1,$2,$2,$1,'project',$3)",
        )
        .bind(project)
        .bind(org)
        .bind(prompter)
        .execute(&pool)
        .await?;

        // Teammate and suspended hold `project: read`; outsider does not.
        grant(&pool, org, project, teammate, &["read"]).await;
        grant(&pool, org, project, suspended, &["read"]).await;

        // Active Slack install + linked prompter.
        let install_id = Uuid::new_v4();
        let conn_id = Uuid::new_v4();
        let link_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id,verified_at)
             VALUES($1,$2,'slack','T_SHARED','U_APP','tok-ref',$3,now())",
        )
        .bind(install_id)
        .bind(org)
        .bind(project)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
             VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')",
        )
        .bind(conn_id)
        .bind(prompter)
        .bind(org)
        .bind(project)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id)
             VALUES($1,$2,'U_PROMPTER',$3,$4)",
        )
        .bind(link_id)
        .bind(install_id)
        .bind(prompter)
        .bind(conn_id)
        .execute(&pool)
        .await?;

        let make_conv_proto = |op: &'static str, caption: &'static str| {
            let pool = pool.clone();
            let state = state.clone();
            async move {
                let conv = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id)
                     VALUES($1,$2,$3,$3,'conversation',true,$4)",
                )
                .bind(conv)
                .bind(org)
                .bind(project)
                .bind(prompter)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation)
                     VALUES($1,$2,$3,$4,$5)",
                )
                .bind(conv)
                .bind(org)
                .bind(project)
                .bind(prompter)
                .bind(op)
                .execute(&pool)
                .await?;
                grant(&pool, org, conv, prompter, &["read", "comment"]).await;

                let html = format!("<!doctype html><html><body><h1>{caption}</h1></body></html>").into_bytes();
                let mut item_new = new(
                    org,
                    project,
                    prompter,
                    &html,
                    "text/html",
                    vec![Target::new(TargetRef::Conversation(conv), Source::Chief)],
                );
                item_new.caption = caption.into();
                let created = create(&state, item_new).await?;
                let ready = finish(&state, created.id, prompter, html.clone()).await?;
                anyhow::Ok((conv, ready.id, html))
            }
        };

        // 1. Shared Slack channel prototype (`C_SHARED`).
        let (shared_conv, shared_media, shared_html) =
            make_conv_proto("op-shared-channel", "Shared channel prototype").await?;
        sqlx::query(
            "INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state)
             VALUES($1,'C_SHARED','1700.1',$2,$3,'ev-shared','answered')",
        )
        .bind(install_id)
        .bind(link_id)
        .bind(shared_conv)
        .execute(&pool)
        .await?;

        // 2. Private Slack DM prototype (`D_PRIVATE`).
        let (dm_conv, dm_media, _) = make_conv_proto("op-private-dm", "Private DM prototype").await?;
        sqlx::query(
            "INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state)
             VALUES($1,'D_PRIVATE','1700.2',$2,$3,'ev-dm','answered')",
        )
        .bind(install_id)
        .bind(link_id)
        .bind(dm_conv)
        .execute(&pool)
        .await?;

        // 3. Personal Studio Web Chief prototype (no `chat_asks` row).
        let (web_conv, web_media, _) =
            make_conv_proto("op-web-chief", "Studio Web Chief prototype").await?;

        let app = crate::router(state.clone());
        let as_prompter = session(&pool, &app, prompter, &"p".repeat(43)).await;
        let as_teammate = session(&pool, &app, teammate, &"t".repeat(43)).await;
        let as_outsider = session(&pool, &app, outsider, &"x".repeat(43)).await;
        let as_suspended = session(&pool, &app, suspended, &"s".repeat(43)).await;

        let shared_uri = format!("/api/v1/media/{shared_media}");
        let dm_uri = format!("/api/v1/media/{dm_media}");
        let web_uri = format!("/api/v1/media/{web_media}");

        // Case 1: Prompter AND Teammate B (with project: read) both get 200 OK on shared channel prototype.
        let (status, _, body) = as_prompter.get(&shared_uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            String::from_utf8_lossy(&body).contains("Shared channel prototype"),
            "prompter must receive the HTML prototype shell"
        );

        let (status, _, body) = as_teammate.get(&shared_uri, None).await;
        assert_eq!(status, StatusCode::OK, "teammate with project:read must open shared Slack prototype");
        assert!(
            String::from_utf8_lossy(&body).contains("Shared channel prototype"),
            "teammate must receive the HTML prototype shell"
        );
        let _ = shared_html;

        // Case 2: Outsider (no project: read) and suspended member get 404 on shared channel prototype.
        assert_eq!(
            as_outsider.get(&shared_uri, None).await.0,
            StatusCode::NOT_FOUND,
            "outsider without project:read must get 404"
        );
        assert_eq!(
            as_suspended.get(&shared_uri, None).await.0,
            StatusCode::NOT_FOUND,
            "suspended org member must fail closed with 404"
        );

        // Case 3: Teammate B STILL gets 404 on private Slack DM AND personal Studio Web Chief prototypes.
        assert_eq!(
            as_prompter.get(&dm_uri, None).await.0,
            StatusCode::OK,
            "prompter can open their own DM prototype"
        );
        assert_eq!(
            as_teammate.get(&dm_uri, None).await.0,
            StatusCode::NOT_FOUND,
            "teammate must get 404 on private Slack DM prototype"
        );
        assert_eq!(
            as_prompter.get(&web_uri, None).await.0,
            StatusCode::OK,
            "prompter can open their own Studio Web Chief prototype"
        );
        assert_eq!(
            as_teammate.get(&web_uri, None).await.0,
            StatusCode::NOT_FOUND,
            "teammate must get 404 on personal Studio Web Chief prototype"
        );

        // Case 4: Teammate B STILL cannot Access::Comment on Prompter's conversation media.
        assert!(
            allows(
                &state,
                prompter,
                org,
                project,
                &TargetRef::Conversation(shared_conv),
                Access::Comment,
            )
            .await?
        );
        assert!(
            !allows(
                &state,
                teammate,
                org,
                project,
                &TargetRef::Conversation(shared_conv),
                Access::Comment,
            )
            .await?,
            "teammate must never have Access::Comment on another member's conversation"
        );
        assert!(
            !allows(
                &state,
                teammate,
                org,
                project,
                &TargetRef::Conversation(dm_conv),
                Access::Read,
            )
            .await?
        );
        assert!(
            !allows(
                &state,
                teammate,
                org,
                project,
                &TargetRef::Conversation(web_conv),
                Access::Read,
            )
            .await?
        );

        // Revoking the Slack install fails closed for Teammate B while Prompter retains access.
        sqlx::query("UPDATE chat_installs SET revoked_at=now() WHERE id=$1")
            .bind(install_id)
            .execute(&pool)
            .await?;
        assert_eq!(
            as_teammate.get(&shared_uri, None).await.0,
            StatusCode::NOT_FOUND,
            "revoked Slack install must fail closed for teammates"
        );
        assert_eq!(as_prompter.get(&shared_uri, None).await.0, StatusCode::OK);

        Ok(())
    })
    .await
}
