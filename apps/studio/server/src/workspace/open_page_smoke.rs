//! An open thread page repeats its reads every few seconds. None of them may wake the
//! project's workspace or keep it awake, and each says whether the page can follow the agent
//! now, so that a page with nothing to follow stops asking.
use super::stored_reply_smoke::{ANSWER, Asked, asked};
use crate::integrations::conversations::{self, fake_harness::Harness};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

/// The states in which no agent can be reached: asleep, starting, lost or unable to start.
const NOT_SERVING: [(&str, Option<&str>); 8] = [
    ("idle", None),
    ("stopping", None),
    ("suspended", None),
    ("requested", None),
    ("starting", None),
    ("lost", None),
    ("requested", Some("access_denied")),
    ("lost", Some("access_denied")),
];

impl Asked {
    /// An answer whose body may still be arriving, as an open stream's is.
    async fn open(&self, path: &str, cookie: &str) -> anyhow::Result<(StatusCode, Body)> {
        let response = crate::intelligence::router()
            .merge(conversations::router())
            .with_state(self.state.clone())
            .oneshot(
                Request::get(path)
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())?,
            )
            .await?;
        Ok((response.status(), response.into_body()))
    }

    async fn get(&self, path: &str, cookie: &str) -> anyhow::Result<(StatusCode, String)> {
        let (status, body) = self.open(path, cookie).await?;
        let body = axum::body::to_bytes(body, 1 << 20).await?;
        Ok((status, String::from_utf8(body.to_vec())?))
    }

    /// Where an open page follows Chief, after the one stored event.
    fn stream_path(&self) -> String {
        format!(
            "/api/v1/conversations/{}/stream?startIndex=1&sessionId=chief-session",
            self.conversation
        )
    }

    /// A stand-in agent in the project's workspace, which holds the session Studio stored.
    async fn serve_agent(&self) -> anyhow::Result<(Harness, tokio::task::JoinHandle<()>)> {
        let agent = Harness::default();
        let stored: Value =
            sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1")
                .bind(self.conversation)
                .fetch_one(&self.state.pool)
                .await?;
        agent
            .sessions
            .lock()
            .unwrap()
            .insert("chief-session".into(), vec![stored]);
        let (url, server) = agent.serve().await?;
        sqlx::query("UPDATE team_workspaces SET generation=1 WHERE project_id=$1")
            .bind(self.project)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'sandbox','sandbox',$3)")
            .bind(Uuid::new_v4())
            .bind(self.project)
            .bind(format!("{url}/sandboxes/test/"))
            .execute(&self.state.pool)
            .await?;
        Ok((agent, server))
    }

    /// The read an open thread page repeats, with the conversation the thread names.
    async fn present(&self, cookie: &str) -> anyhow::Result<(StatusCode, Value)> {
        let (org, thread, conversation) = (self.org, self.thread, self.conversation);
        let (status, body) = self
            .get(&format!("/api/v1/intelligence/presentation?orgId={org}&resourceId={thread}&conversationId={conversation}"), cookie)
            .await?;
        Ok((status, serde_json::from_str(&body)?))
    }

    async fn history(&self, cookie: &str) -> anyhow::Result<(StatusCode, Value)> {
        let (status, body) = self
            .get(
                &format!("/api/v1/conversations/{}", self.conversation),
                cookie,
            )
            .await?;
        Ok((status, serde_json::from_str(&body)?))
    }

    fn asleep(&self, stored_through: &str) -> Value {
        json!({"id":self.conversation,"live":false,"storedThrough":stored_through})
    }

    fn awake(&self) -> Value {
        json!({"id":self.conversation,"live":true,"storedThrough":null})
    }

    /// Studio ends the session Chief answered in. Until the next one exists, the conversation
    /// names none.
    async fn end_session(&self) -> anyhow::Result<()> {
        sqlx::query("UPDATE conversation_sessions SET state='ended',ended_reason='sandbox_replaced',ended_at=now() WHERE conversation_id=$1")
            .bind(self.conversation)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1")
            .bind(self.conversation)
            .execute(&self.state.pool)
            .await?;
        Ok(())
    }

    /// The conversation goes on in the session `next`, which the agent holds.
    async fn next_session(&self, agent: &Harness, next: &str) -> anyhow::Result<()> {
        agent
            .sessions
            .lock()
            .unwrap()
            .insert(next.to_owned(), vec![]);
        sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1")
            .bind(self.conversation)
            .bind(next)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,2,$2,'active')")
            .bind(self.conversation)
            .bind(next)
            .execute(&self.state.pool)
            .await?;
        Ok(())
    }

    /// A question of Chief's that Studio copied while the workspace was awake.
    async fn question(&self) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO intelligence_native_inputs(id,org_id,conversation_id,session_id,input_request_id,input_event_id,delivery_ids,respondent_id,target_id,target_version,audience,policy_revision,native_request,source_snapshot) SELECT $1,r.org_id,$2,'chief-session','names','chief-session:names','{}',$3,r.id,r.version,ARRAY[$3]::uuid[],o.auth_revision,$4,'[]' FROM resources r JOIN organizations o ON o.id=r.org_id WHERE r.id=$5")
            .bind(Uuid::new_v4())
            .bind(self.conversation)
            .bind(self.owner)
            .bind(json!({"requestId":"names","kind":"question","prompt":"Keep the old file names?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":"names","input":{}}}))
            .bind(self.thread)
            .execute(&self.state.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_an_open_page_never_wakes_a_workspace_that_is_not_serving() -> anyhow::Result<()> {
    studio_db::test_util::isolated("open_page_asleep", |pool| async move {
        let asked = asked(pool).await?;
        for (phase, failure) in NOT_SERVING {
            let before = asked.workspace(phase, failure).await?;
            let mut read = vec![];
            for (who, cookie) in [
                ("the owner", &asked.owner_cookie),
                ("a teammate", &asked.teammate_cookie),
            ] {
                read.push((
                    who,
                    asked.present(cookie).await?,
                    asked.history(cookie).await?,
                ));
            }
            assert_eq!(
                asked.workspace_row().await?,
                before,
                "{phase} {failure:?}: an open page asks for no wake and no new start"
            );
            for (who, (status, view), (history_status, history)) in read {
                assert_eq!(status, StatusCode::OK, "{phase} {failure:?}: {who}: {view}");
                assert_eq!(
                    view["agent"],
                    asked.asleep("1.0"),
                    "{phase} {failure:?}: {who} is told that nothing runs"
                );
                assert_eq!(history_status, StatusCode::OK, "{phase} {failure:?}: {who}");
                assert_eq!(history["events"][0]["data"]["message"], ANSWER);
                assert_eq!(
                    history["agent"], view["agent"],
                    "{phase} {failure:?}: {who}: the first read already says so"
                );
            }
        }
        Ok(())
    })
    .await
}

/// The page is also open while the workspace is awake. Only words, or work the agent does,
/// count as use; the page learns that the workspace went to sleep and that it woke.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg and a local stand-in agent; no model calls"]
async fn postgres_an_open_page_lets_the_workspace_sleep_and_follows_it_again() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("open_page_awake", |pool| async move {
        // Reading from an agent that runs is signed as Studio's own service.
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = asked(pool.clone()).await?;
        let (agent, server) = asked.serve_agent().await?;

        asked.workspace("active", None).await?;
        let (status, view) = asked.present(&asked.owner_cookie).await?;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert!(
            agent.bounded_reads.load(Ordering::SeqCst) > 0,
            "the page read from the agent that runs"
        );
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '10 minutes' WHERE project_id=$1")
            .bind(asked.project)
            .execute(&pool)
            .await?;
        let quiet = asked.workspace_row().await?;
        let mut read = vec![];
        for cookie in [&asked.owner_cookie, &asked.teammate_cookie] {
            read.push((asked.present(cookie).await?, asked.history(cookie).await?));
        }
        assert_eq!(
            asked.workspace_row().await?,
            quiet,
            "a page that is only open does not count as use"
        );
        for ((status, view), (_, history)) in read {
            assert_eq!(status, StatusCode::OK, "{view}");
            assert_eq!(view["agent"], asked.awake());
            assert_eq!(history["agent"], asked.awake());
        }

        asked.workspace("suspended", None).await?;
        let (_, view) = asked.present(&asked.owner_cookie).await?;
        assert_eq!(view["agent"], asked.asleep("1.0"), "it went to sleep");
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,1,$2)")
            .bind(asked.conversation)
            .bind(json!({"type":"turn.completed","meta":{"id":"late"},"data":{"turnId":"turn-1"}}))
            .execute(&pool)
            .await?;
        let (_, view) = asked.present(&asked.owner_cookie).await?;
        assert_eq!(
            view["agent"],
            asked.asleep("1.1"),
            "words stored after the page read them are announced"
        );
        asked.workspace("active", None).await?;
        let (_, view) = asked.present(&asked.owner_cookie).await?;
        assert_eq!(view["agent"], asked.awake(), "it woke");
        server.abort();
        Ok(())
    })
    .await
}

/// The page was opened while the workspace was awake, so it holds a stream. A workspace that
/// stops ends no stream: Studio does, without waking it, and the page finds the next answer.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg and a local stand-in agent; no model calls"]
async fn postgres_a_stream_opened_while_awake_ends_when_the_workspace_sleeps() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("open_page_stream", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = asked(pool).await?;
        let (agent, server) = asked.serve_agent().await?;

        // Opened while awake. A quiet stream stays open for as long as the workspace is up.
        asked.workspace("active", None).await?;
        agent.silent.store(true, Ordering::SeqCst);
        let (status, body) = asked
            .open(&asked.stream_path(), &asked.owner_cookie)
            .await?;
        assert_eq!(status, StatusCode::OK);
        let mut stream = body.into_data_stream();
        let first = stream.next().await.expect("the stream opens")?;
        assert_eq!(first, "\n");
        assert!(
            tokio::time::timeout(Duration::from_secs(7), stream.next())
                .await
                .is_err(),
            "a quiet stream of a workspace that is up stays open"
        );

        // It falls asleep.
        let slept = asked.workspace("suspended", None).await?;
        let last = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("the stream ends when the workspace sleeps");
        assert!(last.is_none(), "it ends plainly: {last:?}");
        let (status, body) = asked.get(&asked.stream_path(), &asked.owner_cookie).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(
            asked.workspace_row().await?,
            slept,
            "neither the open stream nor a new try wakes the workspace"
        );

        // Something from elsewhere wakes it, and Chief answers.
        agent.silent.store(false, Ordering::SeqCst);
        asked.workspace("active", None).await?;
        agent.emit(
            "chief-session",
            json!({"type":"message.completed","meta":{"id":"late"},"data":{"turnId":"turn-2","stepIndex":0,"message":"One more thing."}}),
        );
        let (_, view) = asked.present(&asked.owner_cookie).await?;
        assert_eq!(view["agent"], asked.awake(), "the page learns that it woke");
        let (status, body) = asked.get(&asked.stream_path(), &asked.owner_cookie).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("One more thing."), "{body}");
        server.abort();
        Ok(())
    })
    .await
}

/// Longer than the pause after which Studio checks a quiet stream.
const QUIET: Duration = Duration::from_secs(7);
const CHECKED: Duration = Duration::from_secs(10);

/// After a wake the next message starts a new session, while the page still holds a stream on the
/// old one. The agent keeps that stream open, so Studio ends it, and the page finds the answer.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg and a local stand-in agent; no model calls"]
async fn postgres_a_stream_ends_when_the_conversation_goes_on_in_a_new_session()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("open_page_new_session", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = asked(pool.clone()).await?;
        let (agent, server) = asked.serve_agent().await?;
        asked.workspace("active", None).await?;
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '10 minutes' WHERE project_id=$1")
            .bind(asked.project)
            .execute(&pool)
            .await?;
        let before = asked.workspace_row().await?;

        agent.events_only.store(true, Ordering::SeqCst);
        let (status, body) = asked
            .open(&asked.stream_path(), &asked.owner_cookie)
            .await?;
        assert_eq!(status, StatusCode::OK);
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.expect("the stream opens")?, "\n");
        assert!(
            tokio::time::timeout(QUIET, stream.next()).await.is_err(),
            "a quiet stream on the conversation's session stays open"
        );
        asked.end_session().await?;
        assert!(
            tokio::time::timeout(QUIET, stream.next()).await.is_err(),
            "between two sessions there is nothing else to follow"
        );

        asked.next_session(&agent, "next-session").await?;
        let last = tokio::time::timeout(CHECKED, stream.next())
            .await
            .expect("the stream ends when a new session answers");
        assert!(last.is_none(), "it ends plainly: {last:?}");

        // The page still names the old session, with its position there.
        agent.emit(
            "next-session",
            json!({"type":"message.completed","meta":{"id":"next"},"data":{"turnId":"turn-1","stepIndex":0,"message":"From the new session."}}),
        );
        agent.events_only.store(false, Ordering::SeqCst);
        let (status, body) = asked.get(&asked.stream_path(), &asked.owner_cookie).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("From the new session."), "{body}");
        assert_eq!(
            asked.workspace_row().await?,
            before,
            "following neither wakes the workspace nor keeps it awake"
        );
        server.abort();
        Ok(())
    })
    .await
}

/// The old session may still be answering when the conversation has a new one. Its stream stays
/// until its turn is over: as the stored events say it, and then as the stream itself does.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg and a local stand-in agent; no model calls"]
async fn postgres_a_stream_stays_while_its_replaced_session_still_answers() -> anyhow::Result<()> {
    studio_db::test_util::isolated("open_page_last_words", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = asked(pool.clone()).await?;
        let (agent, server) = asked.serve_agent().await?;
        asked.workspace("active", None).await?;
        let started =
            json!({"type":"turn.started","meta":{"id":"started"},"data":{"turnId":"turn-2"}});
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,1,$2)")
            .bind(asked.conversation)
            .bind(&started)
            .execute(&pool)
            .await?;
        agent.emit("chief-session", started);

        // The page has read the start of the turn, so the stream begins after it.
        agent.events_only.store(true, Ordering::SeqCst);
        let path = asked
            .stream_path()
            .replace("startIndex=1", "startIndex=2");
        let (status, body) = asked.open(&path, &asked.owner_cookie).await?;
        assert_eq!(status, StatusCode::OK);
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.expect("the stream opens")?, "\n");
        asked.end_session().await?;
        asked.next_session(&agent, "next-session").await?;
        assert!(
            tokio::time::timeout(QUIET, stream.next()).await.is_err(),
            "a session that thinks for a while still answers"
        );

        agent.emit(
            "chief-session",
            json!({"type":"message.completed","meta":{"id":"last"},"data":{"turnId":"turn-2","stepIndex":0,"message":"The last words."}}),
        );
        let words = tokio::time::timeout(CHECKED, stream.next())
            .await?
            .expect("the last words arrive")?;
        assert!(String::from_utf8_lossy(&words).contains("The last words."));
        assert!(
            tokio::time::timeout(QUIET, stream.next()).await.is_err(),
            "its turn is not over yet"
        );

        // Studio copies nothing more of an ended session: only the stream says that it is over.
        agent.emit(
            "chief-session",
            json!({"type":"turn.completed","meta":{"id":"over"},"data":{"turnId":"turn-2"}}),
        );
        let over = tokio::time::timeout(CHECKED, stream.next())
            .await?
            .expect("the end of the turn arrives")?;
        assert!(String::from_utf8_lossy(&over).contains("turn.completed"));
        let last = tokio::time::timeout(CHECKED, stream.next())
            .await
            .expect("then the stream ends");
        assert!(last.is_none(), "it ends plainly: {last:?}");
        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_a_waiting_question_stays_on_the_page_while_the_workspace_sleeps()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("open_page_question", |pool| async move {
        let asked = asked(pool).await?;
        asked.question().await?;
        for (phase, failure) in NOT_SERVING {
            let before = asked.workspace(phase, failure).await?;
            let (status, view) = asked.present(&asked.owner_cookie).await?;
            assert_eq!(status, StatusCode::OK, "{phase} {failure:?}: {view}");
            assert_eq!(
                view["inputs"][0]["inputRequestId"], "names",
                "{phase} {failure:?}: {view}"
            );
            assert_eq!(
                view["inputs"][0]["canReply"], true,
                "{phase} {failure:?}: {view}"
            );
            assert_eq!(asked.workspace_row().await?, before, "{phase} {failure:?}");
        }
        Ok(())
    })
    .await
}

/// A thread whose delivery has its own sandbox: that sandbox sleeps.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_an_open_page_answers_while_the_delivery_sandbox_sleeps() -> anyhow::Result<()> {
    studio_db::test_util::isolated("open_page_delivery", |pool| async move {
        let asked = asked(pool.clone()).await?;
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Open page',$1::text,now()+interval '1 hour')")
            .bind(grant)
            .bind(asked.owner)
            .bind(asked.org)
            .bind(asked.project)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed')")
            .bind(asked.thread)
            .bind(asked.org)
            .bind(asked.project)
            .bind(asked.conversation)
            .bind(asked.owner)
            .bind(grant)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id) VALUES($1,'openshell','suspended',1,'delivery')")
            .bind(asked.thread)
            .execute(&pool)
            .await?;
        let sandbox = || async {
            sqlx::query_scalar::<_, Value>("SELECT to_jsonb(e) FROM team_delivery_environments e WHERE thread_id=$1")
                .bind(asked.thread)
                .fetch_one(&asked.state.pool)
                .await
        };
        let before = (sandbox().await?, asked.workspace("suspended", None).await?);
        let (status, view) = asked.present(&asked.owner_cookie).await?;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["agent"], asked.asleep("1.0"));
        assert_eq!(asked.history(&asked.owner_cookie).await?.1["agent"], asked.asleep("1.0"));
        assert_eq!((sandbox().await?, asked.workspace_row().await?), before);
        Ok(())
    })
    .await
}

/// What must not change: a refused reader gets nothing, words still wake the workspace, and
/// Chief's own page still asks for Chief.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_an_open_page_keeps_access_and_the_wakes_people_ask_for() -> anyhow::Result<()> {
    studio_db::test_util::isolated("open_page_unchanged", |pool| async move {
        let asked = asked(pool.clone()).await?;
        asked.question().await?;
        asked.workspace("suspended", None).await?;
        let refused = conversations::load(&asked.state, asked.owner, asked.conversation, "comment").await;
        assert!(refused.is_err(), "the message waits for the workspace");
        assert!(asked.workspace_row().await?["wake_requested_at"].is_string(), "words wake it");

        asked.workspace("suspended", None).await?;
        let chief = conversations::ensure(&asked.state, asked.owner, asked.org, None, Some(asked.project), "open-page-chief").await?;
        let (status, body) = asked
            .get(&format!("/api/v1/intelligence/presentation?orgId={}&conversationId={chief}", asked.org), &asked.owner_cookie)
            .await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(asked.workspace_row().await?["wake_requested_at"].is_string(), "Chief's own page wakes it");

        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4())
            .bind(asked.org)
            .bind(asked.conversation)
            .bind(asked.teammate)
            .execute(&pool)
            .await?;
        asked.workspace("suspended", None).await?;
        for (status, body) in [
            asked.present(&asked.teammate_cookie).await?,
            asked.history(&asked.teammate_cookie).await?,
        ] {
            let body = body.to_string();
            assert!(status.is_client_error(), "{status}: {body}");
            for hidden in [asked.conversation.to_string().as_str(), ANSWER, "old file names", "storedThrough"] {
                assert!(!body.contains(hidden), "{body}");
            }
        }
        Ok(())
    })
    .await
}
