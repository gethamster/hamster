//! Try again in a conversation several people write in: it repeats the one message whose turn
//! failed, with its files, for the person who wrote it and for nobody else.
use super::*;
use crate::integrations::conversations::{self, fake_harness::Harness};
use crate::provider_models::fallback::{attach_to_failed_ask, failure_to_retry, retry};

const DEAD_KEY: &str = "team_model_key_invalid";

type Posted = Arc<Mutex<Vec<String>>>;

struct Shared {
    state: AppState,
    harness: Harness,
    install: Install,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    /// Started the conversation and administers the instance.
    starter: Uuid,
    /// A member who takes part in its Slack thread.
    other: Uuid,
}

impl Shared {
    async fn session(&self) -> anyhow::Result<String> {
        Ok(
            sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
                .bind(self.id)
                .fetch_one(&self.state.pool)
                .await?,
        )
    }

    async fn fails(&self) -> anyhow::Result<()> {
        self.harness.fail_turn(&self.session().await?, DEAD_KEY);
        Ok(())
    }

    /// The member asks for something, and the turn they asked for fails.
    async fn members_turn_fails(&self) -> anyhow::Result<()> {
        conversations::send(
            &self.state,
            self.other,
            self.id,
            "first-thing",
            MEMBERS_WORDS,
        )
        .await?;
        self.fails().await
    }

    /// Whom the latest message Chief got acts as.
    fn last_sender(&self) -> Uuid {
        let signed = self.harness.signed.lock().unwrap();
        let context = signed.last().expect("a signed message");
        context
            .get("speaker_id")
            .unwrap_or(&context["actor_id"])
            .as_str()
            .and_then(|id| id.parse().ok())
            .expect("a member")
    }

    /// Try again is the member's alone, and sends their own words once.
    async fn is_the_members_to_repeat(&self) -> anyhow::Result<()> {
        let before = self.sent().len();
        let refused = retry(&self.state, self.id, self.starter, None).await;
        assert!(
            matches!(&refused, Err(AppError::ForbiddenBecause(text)) if text.contains("person who wrote")),
            "{refused:?}"
        );
        assert!(self.offer(self.starter).await?["tryAgain"].is_null());
        assert_eq!(self.sent().len(), before);
        retry(&self.state, self.id, self.other, None).await?;
        assert_eq!(self.sent().len(), before + 1);
        assert_eq!(self.last_sender(), self.other);
        let words = self.sent().last().unwrap()["message"].to_string();
        assert!(words.contains(MEMBERS_WORDS), "{words}");
        Ok(())
    }

    fn sent(&self) -> Vec<Value> {
        self.harness.messages.lock().unwrap().clone()
    }

    /// What `viewer` reads about the failed ask.
    async fn offer(&self, viewer: Uuid) -> anyhow::Result<Value> {
        let mut read =
            json!({"status":"failed","error":{"message":"It failed.","failure":{"code":DEAD_KEY}}});
        attach_to_failed_ask(&self.state, self.id, viewer, &mut read).await?;
        Ok(read["modelFallback"].clone())
    }

    /// Nobody can send anything again, and nothing was sent.
    async fn repeats_nothing(&self, pressed: Option<&str>, why: &str) -> anyhow::Result<()> {
        let before = self.sent().len();
        for person in [self.starter, self.other] {
            let refused = retry(&self.state, self.id, person, pressed).await;
            assert!(
                matches!(&refused, Err(AppError::Conflict(text)) if text.contains("no failed message")),
                "{why}: {refused:?}"
            );
        }
        assert_eq!(self.sent().len(), before, "{why}");
        Ok(())
    }

    /// Presses Try again on a page of `person`, which sends `body`, and returns the answer's status.
    async fn press_on_page(&self, person: Uuid, body: Option<Value>) -> anyhow::Result<u16> {
        use sha2::{Digest, Sha256};
        let token = Uuid::new_v4().simple().to_string().repeat(2)[..43].to_owned();
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(person).bind(hex::encode(Sha256::digest(token.as_bytes()))).execute(&self.state.pool).await?;
        let mut browser = self.state.clone();
        Arc::make_mut(&mut browser.config).smoke_token = Some("fixture".into());
        let origin = hex::encode(Sha256::digest("http://localhost"));
        let request = axum::http::Request::post(format!(
            "/api/v1/conversations/{}/model-fallback/retry",
            self.id
        ))
        .header(
            "Cookie",
            format!("studio-session-{}={token}", &origin[..12]),
        )
        .header("Origin", "http://localhost")
        .header("X-Studio-CSRF", "synthetic-csrf");
        let request = match body {
            Some(body) => request
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from(body.to_string())),
            None => request.body(axum::body::Body::empty()),
        }?;
        let page = crate::provider_models::fallback::router().with_state(browser);
        let answer = tower::ServiceExt::oneshot(page, request).await?;
        Ok(answer.status().as_u16())
    }

    async fn press(&self, user: &str, value: String) -> anyhow::Result<()> {
        let click = json!({"kind":"model_fallback_click","user":user,"conversation":"C_TEST","messageTs":"1700.6","threadTs":"1700.1","actionId":crate::chat::slack::MODEL_FALLBACK_RETRY_ACTION_ID,"value":value});
        super::super::model_fallback_click(&self.state, &self.install, &click).await?;
        Ok(())
    }
}

const MEMBERS_WORDS: &str = "Do the first thing";
const STARTERS_WORDS: &str = "Do the second thing";

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_try_again_repeats_the_failed_message_for_its_writer() -> anyhow::Result<()> {
    in_a_shared_talk("try_again_writer", exercise_repeat)
}

/// Two people write one after the other, and only the first one's turn fails.
#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_try_again_repeats_its_own_message_after_somebody_else_wrote() -> anyhow::Result<()> {
    in_a_shared_talk("try_again_wrote", |talk, _| async move {
        conversations::send(
            &talk.state,
            talk.other,
            talk.id,
            "first-thing",
            MEMBERS_WORDS,
        )
        .await?;
        let session = talk.session().await?;
        let turn = talk.harness.events(&session).last().unwrap()["data"]["turnId"].clone();
        // Whether Chief takes it now or it waits, it is not the message that fails.
        let _ = conversations::send(
            &talk.state,
            talk.starter,
            talk.id,
            "second-thing",
            STARTERS_WORDS,
        )
        .await;
        talk.harness.fail(&session, &turn, DEAD_KEY);
        talk.is_the_members_to_repeat().await
    })
}

/// After one person's turn failed, another person's message does not reach Chief. Each of them
/// can send their own words again, and only those.
#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_each_person_sends_only_their_own_words_again() -> anyhow::Result<()> {
    in_a_shared_talk("try_again_each", |talk, _| async move {
        talk.members_turn_fails().await?;
        let second = || {
            conversations::send(
                &talk.state,
                talk.starter,
                talk.id,
                "second-thing",
                STARTERS_WORDS,
            )
        };
        let taken = talk.sent().len();
        talk.harness
            .conflict_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(second().await.is_err(), "Chief did not take it");
        assert_eq!(talk.sent().len(), taken);
        talk.is_the_members_to_repeat().await?;
        let session = talk.session().await?;
        for event in [
            json!({"type":"message.completed","data":{"message":"The first thing is done"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ] {
            talk.harness.emit(&session, event);
        }
        second().await?;
        assert_eq!(talk.sent().len(), taken + 2);
        assert_eq!(talk.last_sender(), talk.starter);
        let words = talk.sent().last().unwrap()["message"].to_string();
        assert!(words.contains(STARTERS_WORDS), "{words}");
        assert!(!words.contains(MEMBERS_WORDS), "{words}");
        Ok(())
    })
}

/// A conversation that `other` joined in the Slack thread it posts to. `body` also gets what
/// Slack was asked to post.
fn in_a_shared_talk<F, Fut>(name: &'static str, body: F) -> anyhow::Result<()>
where
    F: FnOnce(Shared, Posted) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send,
{
    slack_fixture::on_large_stack(move || async move {
        let posted = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = posted.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let captured = captured.clone();
            async move {
                if uri.path().starts_with("/chat.post") {
                    captured.lock().unwrap().push(body);
                }
                Json(match uri.path() {
                    "/conversations.members" => json!({"ok":true,"members":["U_MEMBER","U_OTHER"],"response_metadata":{"next_cursor":""}}),
                    "/conversations.info" => json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false}}),
                    _ => json!({"ok":true,"ts":"1700.6","channel":"C_TEST","messages":[]}),
                })
            }
        });
        slack_fixture::with_linked_member(name, router, move |member| async move {
            body(shared_talk(member).await?, posted).await
        })
        .await
    })
}

async fn shared_talk(member: slack_fixture::Member) -> anyhow::Result<Shared> {
    let slack_fixture::Member {
        state,
        pool,
        harness,
        org,
        project,
        actor: starter,
        grant,
        install: app,
        link,
    } = member;
    let install = install(&state, app).await?.unwrap();
    let (other, second) = slack_fixture::other_member(&state, org, project).await?;
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OTHER',$3,$4)")
        .bind(Uuid::new_v4()).bind(app).bind(other).bind(second.id).execute(&pool).await?;
    sqlx::query("UPDATE chat_installs SET project_id=$2,app_version=17 WHERE id=$1")
        .bind(app)
        .bind(project)
        .execute(&pool)
        .await?;
    narrow(&state, &install, &grant, "C_TEST", "first", project).await?;
    let first = run(
        &state,
        &grant,
        "chief.start",
        json!({"idempotencyKey":"first","message":"Start here"}),
    )
    .await?;
    let id = Uuid::parse_str(first["invocationId"].as_str().unwrap())?;
    sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'C_TEST','1700.1',$2,$3,'first','answered')")
        .bind(app).bind(link).bind(id).execute(&pool).await?;
    let turn = json!({"type":"event_callback","team_id":"T_TEST","event":{"type":"app_mention","channel":"C_TEST","thread_ts":"1700.1","user":"U_OTHER","ts":"1700.2","text":"<@U_BOT> Draw the plan"}});
    let message = read_message(&install, &turn).unwrap();
    record_ask_origin(&state, &install, &message, id).await?;
    join(&pool, app, &message, other, "mention").await?;
    harness
        .scripted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(Shared {
        state,
        harness,
        install,
        org,
        project,
        id,
        starter,
        other,
    })
}

async fn exercise_repeat(shared: Shared, posted: Posted) -> anyhow::Result<()> {
    let (state, harness) = (shared.state.clone(), shared.harness.clone());
    let pool = state.pool.clone();
    let (org, project, id) = (shared.org, shared.project, shared.id);
    let (starter, other) = (shared.starter, shared.other);
    shared.repeats_nothing(None, "nothing failed").await?;

    // The other member's message, with a file only they can open, fails.
    let file = Uuid::new_v4();
    sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',1,repeat('a',64),'The plan on paper',$5,'ready',now())")
        .bind(file).bind(org).bind(project).bind(other)
        .bind(json!({"store":"test","key":"media/plan","version":"1","sha256":"a".repeat(64)})).execute(&pool).await?;
    let mut budget = 1 << 20;
    let files = crate::media::agent_parts(&state, other, &[file], &mut budget).await?;
    let words = "Other member: Draw the plan";
    conversations::send_chat(
        &state,
        other,
        id,
        "drawing",
        words,
        &files,
        &[file],
        &json!({"place":"channel","speaker":"Other member","words":words}),
    )
    .await?;
    let sent = shared.sent().last().cloned().unwrap();
    shared.fails().await?;
    // Then the starter writes, and their message is refused: Chief never takes it in.
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES($1,$2,$3,'refused','agent_message','refused',$4,'rejected',clock_timestamp())")
        .bind(org).bind(id).bind(starter).bind(json!({"text":"Delete the plan","sourceKind":"human"})).execute(&pool).await?;

    // The starter reads why they cannot send it again, on the page and in Slack.
    let before = shared.sent().len();
    let refused = retry(&state, id, starter, None).await;
    assert!(
        matches!(&refused, Err(AppError::ForbiddenBecause(text)) if text.contains("person who wrote")),
        "{refused:?}"
    );
    let seen = shared.offer(starter).await?;
    assert!(seen["tryAgain"].is_null(), "{seen}");
    assert!(
        seen["text"]
            .as_str()
            .unwrap()
            .ends_with("Only the person who wrote the message can try it again."),
        "{seen}"
    );
    let failure = failure_to_retry(&state, id, starter).await?.unwrap();
    posted.lock().unwrap().clear();
    shared.press("U_MEMBER", format!("{id} {failure}")).await?;
    let told = posted.lock().unwrap().join("\n").replace("%20", " ");
    assert!(
        told.replace('+', " ").contains("person who wrote"),
        "{told}"
    );
    assert_eq!(shared.sent().len(), before, "nobody else's press sends it");

    // The writer sends the same words and the same file again, as themselves.
    let seen = shared.offer(other).await?;
    assert_eq!(seen["tryAgain"], "Try again", "{seen}");
    assert_eq!(seen["failure"], json!(failure), "{seen}");
    let (operation, _) = retry(&state, id, other, Some(&failure)).await?;
    let again = shared.sent().last().cloned().unwrap();
    assert_eq!(shared.sent().len(), before + 1);
    assert_eq!(again["message"], sent["message"]);
    assert!(
        again["message"].to_string().contains(&file.to_string()),
        "{again}"
    );
    let kept: (Uuid, String, Value) = sqlx::query_as("SELECT actor_id,request->>'text',request->'attachments' FROM backend_operations WHERE resource_id=$1 AND operation_id=$2")
        .bind(id).bind(&operation).fetch_one(&pool).await?;
    assert_eq!(kept, (other, words.to_owned(), json!([file])));

    // The message sent again fails too. The button under the first failure is late by now.
    shared.fails().await?;
    shared
        .repeats_nothing(Some(&failure), "a late button")
        .await?;
    let newest = failure_to_retry(&state, id, other).await?.unwrap();
    assert_ne!(newest, failure);
    // A button from before buttons named their failure means the latest one.
    shared.press("U_OTHER", id.to_string()).await?;
    assert_eq!(shared.sent().len(), before + 2);
    assert_eq!(shared.sent().last().unwrap()["message"], sent["message"]);
    // So does a page that was open during an update: it sends no failure, or nothing at all.
    for (times, body) in [(3, None), (4, Some(json!({})))] {
        shared.fails().await?;
        assert_eq!(shared.press_on_page(starter, body.clone()).await?, 403);
        assert_eq!(shared.press_on_page(other, body).await?, 200);
        assert_eq!(shared.sent().len(), before + times);
        assert_eq!(shared.sent().last().unwrap()["message"], sent["message"]);
    }

    // Turns Studio cannot tie to one message: two people's, and one it never recorded.
    let session = shared.session().await?;
    let deliveries: Vec<Value> = harness
        .events(&session)
        .iter()
        .filter(|event| event["type"] == "message.received")
        .map(|event| event["meta"]["deliveryIds"][0].clone())
        .collect();
    for (turn, taken_in) in [
        ("two people", json!([deliveries[0], deliveries[1]])),
        ("unknown", json!(["eve:browser:eve:op:unknown"])),
        ("unnamed", Value::Null),
    ] {
        harness.emit(&session, json!({"type":"message.received","meta":{"deliveryIds":taken_in},"data":{"message":"Both","turnId":turn}}));
        shared.fails().await?;
        shared.repeats_nothing(None, turn).await?;
        assert_eq!(failure_to_retry(&state, id, other).await?, None, "{turn}");
        assert!(shared.offer(other).await?["tryAgain"].is_null(), "{turn}");
    }

    // A new session counts its turns from the start again: only its own message is meant.
    harness.expire_sessions();
    conversations::send(&state, starter, id, "later", "Now something else").await?;
    assert_ne!(shared.session().await?, session);
    shared.fails().await?;
    let refused = retry(&state, id, other, None).await;
    assert!(
        matches!(refused, Err(AppError::ForbiddenBecause(_))),
        "{refused:?}"
    );
    retry(&state, id, starter, None).await?;
    assert!(
        shared.sent().last().unwrap()["message"]
            .to_string()
            .contains("Now something else")
    );
    Ok(())
}
