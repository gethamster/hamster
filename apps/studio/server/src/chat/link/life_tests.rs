//! How long a Slack link lives: through the real, signed request routes, against a stub
//! sign-in service. Each test runs in its own process (`scripts/database_tests.py`), so the
//! process-wide settings below reach only that test.
use crate::{AppState, agent_access::Grant, system_mcp::events};
use axum::{
    Json, Router,
    extract::Path,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

const SIGNING: &str = "link-life-signing-secret";
/// The stub sign-in service's answers other than an HTTP failure status.
const ACTIVE: u16 = 0;
const DISABLED: u16 = 1;
const UNREADABLE: u16 = 2;
/// What the stub's Slack does with a message: posts it, refuses it, or posts it and answers
/// with nothing useful.
const POSTS: u16 = 0;
const REFUSES: u16 = 1;
const LOSES_ANSWER: u16 = 2;

/// The stub's Slack calls: method and body.
type Calls = Arc<Mutex<Vec<(String, String)>>>;

struct Stack {
    state: AppState,
    install: Uuid,
    member: Grant,
    link: Uuid,
    /// What the sign-in service answers about a user.
    answer: Arc<AtomicU16>,
    /// How many times it was asked.
    asked: Arc<AtomicUsize>,
    slack: Calls,
    posting: Arc<AtomicU16>,
}

/// A stub sign-in service at the origin Studio is configured with. It gives nobody a hosted
/// role, and answers for Slack too.
async fn sign_in_service() -> anyhow::Result<(
    String,
    Arc<AtomicU16>,
    Arc<AtomicUsize>,
    Calls,
    Arc<AtomicU16>,
)> {
    let posting = Arc::new(AtomicU16::new(POSTS));
    let posts = posting.clone();
    let slack = Calls::default();
    let calls = slack.clone();
    let (answer, asked) = (
        Arc::new(AtomicU16::new(ACTIVE)),
        Arc::<AtomicUsize>::default(),
    );
    let (says, count) = (answer.clone(), asked.clone());
    let app = Router::new().route(
        "/v2/users/{id}",
        get(move |Path(id): Path<String>| {
            count.fetch_add(1, SeqCst);
            let says = says.load(SeqCst);
            async move {
                let state = |state: &str| {
                    Json(json!({"user": {"userId": id, "state": state}})).into_response()
                };
                match says {
                    ACTIVE => state("USER_STATE_ACTIVE"),
                    DISABLED => state("USER_STATE_INACTIVE"),
                    UNREADABLE => "not json".into_response(),
                    status => StatusCode::from_u16(status).unwrap().into_response(),
                }
            }
        }),
    )
    .route(
        "/management/v1/users/grants/_search",
        post(|| async { Json(json!({"result": []})) }),
    )
    .fallback(move |uri: axum::http::Uri, body: String| {
        let method = uri.path().trim_start_matches('/').to_owned();
        let posting = posts.load(SeqCst);
        let answer = match (method.as_str(), posting) {
            ("chat.postMessage", REFUSES) => json!({"ok": false, "error": "internal_error"}),
            ("chat.postMessage", LOSES_ANSWER) => json!({"ok": true}),
            ("conversations.open", _) => json!({"ok": true, "channel": {"id": "D1"}}),
            ("conversations.history", _) => {
                // What was posted, with the metadata it was posted with.
                let messages: Vec<Value> = calls.lock().unwrap().iter()
                    .filter(|(method, _)| method == "chat.postMessage")
                    .filter_map(|(_, body)| url::form_urlencoded::parse(body.as_bytes())
                        .find(|(key, _)| key == "metadata")
                        .and_then(|(_, value)| serde_json::from_str::<Value>(&value).ok()))
                    .map(|metadata| json!({"ts": "1700000001.000100", "metadata": metadata}))
                    .collect();
                json!({"ok": true, "messages": messages})
            }
            _ => json!({"ok": true, "channel": "D1", "ts": "1700000001.000100", "message_ts": "1700000001.000100",
                "user": {"id": "U1", "team_id": "T1", "profile": {"display_name": "ana"}}}),
        };
        if (method.as_str(), posting) != ("chat.postMessage", REFUSES) {
            calls.lock().unwrap().push((method, body.replace('+', " ")));
        }
        async { Json(answer) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let token = std::env::temp_dir().join(format!("link-life-{}", Uuid::new_v4()));
    std::fs::write(&token, "disposable-fixture-token")?;
    // SAFETY: this process runs one test, and nothing else reads these yet.
    unsafe {
        for (name, value) in [
            ("STUDIO_OIDC_ISSUER", origin.as_str()),
            ("STUDIO_ZITADEL_API_URL", origin.as_str()),
            ("STUDIO_ZITADEL_SERVICE_TOKEN_FILE", token.to_str().unwrap()),
            ("STUDIO_OIDC_CLIENT_ID", "fixture-client"),
            ("STUDIO_ZITADEL_ORG_ID", "fixture-org"),
            ("STUDIO_ZITADEL_PROJECT_ID", "fixture-project"),
            ("STUDIO_SLACK_API_URL", origin.as_str()),
            (
                "STUDIO_SECRETS_KEYS",
                "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            ),
        ] {
            std::env::set_var(name, value);
        }
        std::env::remove_var("STUDIO_ZITADEL_SERVICE_KEY_FILE");
        std::env::remove_var("STUDIO_IDENTITY_ROLE_SYNC");
    }
    Ok((origin, answer, asked, slack, posting))
}

impl Stack {
    /// Slack user U1 in workspace T1, linked to a member whose sign-in account is active.
    async fn start(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let (issuer, answer, asked, slack, posting) = sign_in_service().await?;
        crate::variables::sealed::register(&pool);
        let state = events::tests::state_for(pool.clone()).await?;
        let member = events::tests::member(&state, "Ana").await?;
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject,recovery) VALUES($1,$2,$3,'ana',false)")
            .bind(Uuid::new_v4()).bind(member.actor_id).bind(&issuer).execute(&pool).await?;
        let install = Uuid::new_v4();
        let secret =
            crate::variables::secret_store::store(install, Uuid::new_v4(), SIGNING).await?;
        let token =
            crate::variables::secret_store::store(install, Uuid::new_v4(), "xoxb-test").await?;
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,verification_reference,app_version) VALUES($1,$2,'slack','T1','UBOT',$4,$3,$5)")
            .bind(install).bind(member.org_id).bind(&secret).bind(&token).bind(crate::chat::slack::MANIFEST_VERSION as i32).execute(&pool).await?;
        sqlx::query("UPDATE agent_connections SET client_id='slack',label='Slack' WHERE id=$1")
            .bind(member.id)
            .execute(&pool)
            .await?;
        let link = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U1',$3,$4)")
            .bind(link).bind(install).bind(member.actor_id).bind(member.id).execute(&pool).await?;
        let stack = Self {
            state,
            install,
            member,
            link,
            answer,
            asked,
            slack,
            posting,
        };
        stack.age(0.0, 30.0).await?;
        Ok(stack)
    }

    /// Studio has no test clock, so the row is aged: made `old` days ago, `left` days to go.
    async fn age(&self, old: f64, left: f64) -> anyhow::Result<()> {
        sqlx::query("UPDATE agent_connections SET created_at=now()-$2*interval '1 day',expires_at=now()+$3*interval '1 day' WHERE id=$1")
            .bind(self.member.id).bind(old).bind(left).execute(&self.state.pool).await?;
        Ok(())
    }

    /// Days until the connection ends, to one decimal.
    async fn left(&self) -> anyhow::Result<f64> {
        Ok(sqlx::query_scalar("SELECT round((extract(epoch FROM expires_at-now())/86400)::numeric,1)::float8 FROM agent_connections WHERE id=$1")
            .bind(self.member.id).fetch_one(&self.state.pool).await?)
    }

    /// Whether the link and its connection are live.
    async fn live(&self) -> anyhow::Result<(bool, bool)> {
        Ok(sqlx::query_as("SELECT l.revoked_at IS NULL,c.revoked_at IS NULL AND c.token_hash IS NOT NULL AND c.expires_at>now() FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id WHERE l.id=$1")
            .bind(self.link).fetch_one(&self.state.pool).await?)
    }

    /// Posts `body` as Slack does, signed `ago` seconds ago with `secret`.
    async fn send(&self, route: &str, body: String, secret: &str, ago: i64) -> StatusCode {
        self.deliver(route, body, secret, ago, false).await
    }

    /// As [`Self::send`]; `again` marks it as Slack marks a request it repeats.
    async fn deliver(
        &self,
        route: &str,
        body: String,
        secret: &str,
        ago: i64,
        again: bool,
    ) -> StatusCode {
        let at = (chrono::Utc::now().timestamp() - ago).to_string();
        let signature =
            crate::chat::slack::verify::sign(secret.as_bytes(), &at, body.as_bytes()).unwrap();
        let mut request =
            axum::http::Request::post(format!("/api/v1/chat/slack/{route}/{}", self.member.org_id))
                .header("x-slack-request-timestamp", at)
                .header("x-slack-signature", signature);
        if again {
            request = request.header("x-slack-retry-num", "1");
        }
        let request = request.body(axum::body::Body::from(body)).unwrap();
        crate::chat::ingress::router()
            .with_state(self.state.clone())
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    /// Whether the link gets its 30 days again. It happens beside the request, never before its
    /// answer, so this waits for it.
    async fn extended(&self) -> anyhow::Result<bool> {
        for _ in 0..50 {
            if self.left().await? == 30.0 {
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(false)
    }

    /// Whether the link still has `left` days after the time an extension takes.
    async fn kept_at(&self, left: f64) -> anyhow::Result<bool> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(self.left().await? == left)
    }

    /// The reasons recorded for this link's end.
    async fn reasons(&self) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar("SELECT data->>'reason' FROM audit_events WHERE action='chat_link.ended' AND data->>'link'=$1")
            .bind(self.link.to_string()).fetch_all(&self.state.pool).await?)
    }

    /// Makes an ended link and its connection live again, for the next case.
    async fn restore(&self) -> anyhow::Result<()> {
        sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1")
            .bind(self.link)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("UPDATE agent_connections SET revoked_at=NULL,token_hash=$2 WHERE id=$1")
            .bind(self.member.id)
            .bind(Uuid::new_v4().to_string())
            .execute(&self.state.pool)
            .await?;
        sqlx::query("DELETE FROM audit_events WHERE action='chat_link.ended'")
            .execute(&self.state.pool)
            .await?;
        self.age(20.0, 10.0).await
    }

    /// Two servers sweep and send at the same time, twice. Returns the messages sent, and
    /// forgets them.
    async fn sweep(&self) -> anyhow::Result<Vec<String>> {
        use crate::chat::prompts::{lapse, post_next};
        for _ in 0..2 {
            let (one, two) = tokio::join!(lapse(&self.state), lapse(&self.state));
            one.and(two)?;
            let (one, two) = tokio::join!(post_next(&self.state), post_next(&self.state));
            one.and(two)?;
        }
        Ok(std::mem::take(&mut *self.slack.lock().unwrap())
            .into_iter()
            .filter(|(method, _)| method == "chat.postMessage")
            .map(|(_, body)| body)
            .collect())
    }

    async fn run(&self, sql: &str) -> anyhow::Result<()> {
        sqlx::query(sql).execute(&self.state.pool).await?;
        Ok(())
    }

    async fn extend(&self) -> crate::error::AppResult<bool> {
        super::extend(&self.state, self.install, "U1").await
    }

    async fn install(&self) -> anyhow::Result<crate::chat::Install> {
        Ok(crate::chat::install(&self.state, self.install)
            .await?
            .expect("live install"))
    }

    async fn click(&self, team: &str, payload: Value) -> StatusCode {
        let mut payload = payload;
        payload["user"] = json!({"id": "U1"});
        payload["team"] = json!({"id": team});
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &payload.to_string())
            .finish();
        self.send("actions", body, SIGNING, 0).await
    }

    async fn event(&self, team: &str, event: Value) -> StatusCode {
        let body = json!({"type":"event_callback","team_id":team,"event_id":format!("Ev{}",Uuid::new_v4()),"event":event});
        self.send("events", body.to_string(), SIGNING, 0).await
    }
}

fn direct_message() -> Value {
    json!({"type":"message","channel_type":"im","channel":"D1","user":"U1","text":"hello","ts":"1700000000.000100"})
}

/// The fault: a link ended on day 30 however much the person used it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_link_in_use_outlives_day_30() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_day_30", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        stack.age(29.0, 1.0).await?;
        assert_eq!(stack.event("T1", direct_message()).await, StatusCode::OK);
        assert!(stack.extended().await?);
        // Two days later.
        sqlx::query("UPDATE agent_connections SET created_at=created_at-interval '2 days',expires_at=expires_at-interval '2 days' WHERE id=$1")
            .bind(stack.member.id).execute(&pool).await?;
        crate::chat::prompts::lapse(&stack.state).await?;
        let told: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_prompts WHERE kind='relink'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            (stack.live().await?, told),
            ((true, true), 0),
            "the link of a person who used Hamster yesterday must not end"
        );
        Ok(())
    })
    .await
}

fn prompt_click() -> Value {
    json!({"type":"block_actions","channel":{"id":"D1"},"message":{"ts":"1700000000.000200"},"container":{"type":"message","channel_id":"D1","message_ts":"1700000000.000200"},
        "actions":[{"type":"button","action_id":"prompt_0","value":format!("{}:yes",Uuid::new_v4()),"action_ts":format!("{}.0002",chrono::Utc::now().timestamp_micros())}]})
}

fn command() -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("command", "/hamster"),
            ("text", "help"),
            ("user_id", "U1"),
            ("channel_id", "D1"),
            ("team_id", "T1"),
            ("trigger_id", "1.2"),
        ])
        .finish()
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_only_what_a_person_does_extends_a_link() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_use", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        // Another client of the same member has its own 30 days.
        let other: Uuid = sqlx::query_scalar("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'claude-code','Mine',$5,now()+interval '3 days') RETURNING id")
            .bind(Uuid::new_v4()).bind(stack.member.actor_id).bind(stack.member.org_id).bind(stack.member.project_id).bind(Uuid::new_v4().to_string()).fetch_one(&pool).await?;
        let others_date = || sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>("SELECT expires_at FROM agent_connections WHERE id=$1").bind(other).fetch_one(&pool);
        let before = others_date().await?;

        let home = |tab: &str| json!({"type":"app_home_opened","user":"U1","channel":"D1","tab":tab});
        let mention = json!({"type":"app_mention","channel":"C1","user":"U1","text":"<@UBOT> hi","ts":"1700000000.000300"});
        for (name, event) in [("message", direct_message()), ("mention", mention), ("home", home("home"))] {
            // One hour left: an answer that takes longer than that is still delivered.
            stack.age(29.0, 1.0 / 24.0).await?;
            assert_eq!(stack.event("T1", event).await, StatusCode::OK, "{name}");
            assert!(stack.extended().await?, "{name}");
        }
        stack.age(20.0, 10.0).await?;
        assert_eq!(stack.click("T1", prompt_click()).await, StatusCode::OK);
        assert!(stack.extended().await?, "button");
        stack.age(20.0, 10.0).await?;
        stack.click("T1", json!({"type":"view_submission","view":{"callback_id":"hamster_submit","id":"V1","state":{"values":{}}}})).await;
        assert!(stack.extended().await?, "form");
        stack.age(20.0, 10.0).await?;
        assert_eq!(stack.send("commands", command(), SIGNING, 0).await, StatusCode::OK);
        assert!(stack.extended().await?, "command");

        stack.age(20.0, 10.0).await?;
        let asked = stack.asked.load(SeqCst);
        let mut by_bot = direct_message();
        by_bot["bot_id"] = json!("B1");
        for event in [
            json!({"type":"link_shared","user":"U1","channel":"C1","message_ts":"1.1","links":[{"url":"http://localhost/x","domain":"localhost"}]}),
            json!({"type":"reaction_added","user":"U1","reaction":"eyes","item":{"type":"message","channel":"C1","ts":"1.1"}}),
            json!({"type":"assistant_thread_context_changed","assistant_thread":{"user_id":"U1","channel_id":"D1","thread_ts":"1.1","context":{"channel_id":"C1"}}}),
            json!({"type":"assistant_thread_started","assistant_thread":{"user_id":"U1","channel_id":"D1","thread_ts":"1.1","context":{}}}),
            json!({"type":"user_change","user":{"id":"U1","team_id":"T1"}}),
            // A channel message the app has nothing to do with.
            json!({"type":"message","channel_type":"channel","channel":"C9","user":"U1","text":"lunch?","ts":"1700000000.000400"}),
            home("messages"),
            by_bot,
        ] {
            stack.event("T1", event).await;
        }
        // An app that writes in the person's name is answered, but it is not the person's use.
        let stored = || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chat_events").fetch_one(&pool);
        for (mark, value) in [
            ("app_id", json!("A1")),
            ("bot_profile", json!({"id":"B1","app_id":"A1","name":"Claude"})),
            ("text", json!("hello *Sent using* <@U0APP|Claude>")),
            ("blocks", json!([{"type":"context","elements":[{"type":"mrkdwn","text":"*Sent using* <@U0APP>"}]}])),
        ] {
            let before = stored().await?;
            for mut event in [
                direct_message(),
                json!({"type":"app_mention","channel":"C1","user":"U1","text":"<@UBOT> hi","ts":"1700000000.000500"}),
            ] {
                event[mark] = value.clone();
                if mark == "text" && event["type"] == "app_mention" {
                    event["text"] = json!("<@UBOT> hi *Sent using* <@U0APP|Claude>");
                }
                assert_eq!(stack.event("T1", event).await, StatusCode::OK, "{mark}");
            }
            assert_eq!(stored().await?, before + 2, "{mark}: still answered");
        }
        // Another workspace, a wrong signature, an old timestamp.
        stack.event("T2", direct_message()).await;
        stack.event("T2", home("home")).await;
        stack.click("T2", prompt_click()).await;
        let body = json!({"type":"event_callback","team_id":"T1","event_id":"EvBad","event":direct_message()}).to_string();
        for (secret, ago) in [("another-secret", 0), (SIGNING, 3600)] {
            assert_eq!(stack.send("events", body.clone(), secret, ago).await, StatusCode::UNAUTHORIZED);
            assert_ne!(stack.send("commands", command(), secret, ago).await, StatusCode::OK);
        }
        assert!(stack.kept_at(10.0).await?);
        assert_eq!(stack.asked.load(SeqCst), asked);
        assert_eq!(others_date().await?, before);
        Ok(())
    })
    .await
}

/// Slack sends a request again when it got no answer in time. The person acted once.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_repeated_delivery_is_not_a_new_use() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_retry", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let wrap = |event: Value| {
            json!({"type":"event_callback","team_id":"T1","event_id":"EvOnce","event":event})
                .to_string()
        };
        let message = wrap(direct_message());
        let home = wrap(json!({"type":"app_home_opened","user":"U1","channel":"D1","tab":"home"}));
        for (name, body) in [("message", message), ("home", home)] {
            stack.age(20.0, 10.0).await?;
            assert_eq!(
                stack
                    .deliver("events", body.clone(), SIGNING, 0, false)
                    .await,
                StatusCode::OK
            );
            assert!(stack.extended().await?, "{name}");
            stack.age(20.0, 10.0).await?;
            assert_eq!(
                stack.deliver("events", body, SIGNING, 0, true).await,
                StatusCode::OK
            );
            assert!(stack.kept_at(10.0).await?, "{name}");
        }
        // A repeat of a message that was never stored is its first delivery.
        sqlx::query("DELETE FROM chat_events")
            .execute(&pool)
            .await?;
        stack
            .deliver("events", wrap(direct_message()), SIGNING, 0, true)
            .await;
        assert!(stack.extended().await?);
        Ok(())
    })
    .await
}

/// Suspending a member ends their link at once: nothing has swept when they are restored.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_restored_member_links_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_suspend", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let (ana, org) = (stack.member.actor_id, stack.member.org_id);
        let bob = events::roleplay_eval::teammate(&stack.state, &stack.member, "Bob").await?;
        let admin = studio_identity::settings::Caller {
            authority: studio_identity::settings::Authority::Agent(&stack.member),
            target: studio_identity::settings::Target::Organization(org),
        }
        .person(&stack.state)
        .await?;
        // The link is Bob's, so Ana can suspend him.
        sqlx::query("UPDATE agent_connections SET actor_id=$1 WHERE id=$2")
            .bind(bob.actor_id)
            .bind(stack.member.id)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE chat_links SET actor_id=$1")
            .bind(bob.actor_id)
            .execute(&pool)
            .await?;
        let set = |active| {
            crate::authz::change_membership_as(&stack.state, ana, org, bob.actor_id, active)
        };

        assert_eq!(stack.live().await?, (true, true));
        set(false).await?;
        set(true).await?;
        assert_eq!(stack.live().await?, (false, false));
        assert_eq!(stack.reasons().await?, ["suspended"]);

        // The identity API suspends too.
        stack.restore().await?;
        for active in [false, true] {
            let request = axum::http::Request::post(format!(
                "/api/v1/identity/{org}/users/{}/active",
                bob.actor_id
            ))
            .header("content-type", "application/json")
            .extension(admin)
            .body(axum::body::Body::from(
                json!({"active": active}).to_string(),
            ))?;
            let router = crate::auth::identity_admin::router().with_state(stack.state.clone());
            assert_eq!(router.oneshot(request).await?.status(), StatusCode::OK);
        }
        assert_eq!(stack.live().await?, (false, false), "identity API");
        assert_eq!(stack.reasons().await?, ["suspended"]);

        // Another end holds the link and needs the organization next: they take turns.
        stack.restore().await?;
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT 1 FROM chat_links WHERE id=$1 FOR UPDATE")
            .bind(stack.link)
            .execute(&mut *tx)
            .await?;
        let state = stack.state.clone();
        let suspend = tokio::spawn(async move {
            crate::authz::change_membership_as(&state, ana, org, bob.actor_id, false).await
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!suspend.is_finished());
        assert_eq!(
            super::end(&mut tx, &[stack.link], Some(super::REPLACED))
                .await?
                .len(),
            1
        );
        tx.commit().await?;
        suspend.await??;
        assert_eq!(stack.reasons().await?, [super::REPLACED], "ended once");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_link_is_extended_late_once_and_never_past_its_maximum() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_window", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        for (old, left, extended, after) in [
            (14.0, 16.0, false, 16.0),
            (20.0, 10.0, true, 30.0),
            (160.0, 10.0, true, 20.0),
            // Ends on day 180 already: nothing to gain, so the sign-in service is not asked.
            (170.0, 10.0, false, 10.0),
            (30.0, -0.1, false, -0.1),
        ] {
            stack.age(old, left).await?;
            let asked = stack.asked.load(SeqCst);
            assert_eq!(stack.extend().await?, extended, "{old} days old");
            assert_eq!(stack.left().await?, after, "{old} days old");
            assert_eq!(
                stack.asked.load(SeqCst) - asked,
                usize::from(extended),
                "{old} days old"
            );
        }
        stack.age(20.0, 10.0).await?;
        let (one, two) = tokio::join!(stack.extend(), stack.extend());
        assert_ne!(one?, two?, "two uses at once write once");

        // At its maximum the link ends while in use, without an alarm, and a new one is offered.
        stack.age(180.02, -0.01).await?;
        assert_eq!(stack.event("T1", direct_message()).await, StatusCode::OK);
        assert!(stack.kept_at(0.0).await?);
        let ended = {
            let mut tx = pool.begin().await?;
            let ended = super::end(&mut tx, &[stack.link], None).await?;
            tx.commit().await?;
            ended
        };
        assert_eq!(ended[0].reason, "max_age");
        assert!(!super::lost_in_use(&stack.state, &ended[0]).await?);
        assert_eq!(stack.live().await?, (false, false));
        let message = crate::chat::Message {
            user: "U1".into(),
            conversation: "D1".into(),
            thread: "1.1".into(),
            in_thread: false,
            text: "hello".into(),
            direct: true,
            mention: false,
            mentions_other: false,
            files: Vec::new(),
        };
        let install = stack.install().await?;
        assert!(
            crate::chat::worker::active_link(&stack.state, &install, &message, None, false)
                .await?
                .is_none()
        );
        let offers: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_link_offers")
            .fetch_one(&pool)
            .await?;
        assert_eq!(offers, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_link_is_extended_only_for_a_person_who_can_sign_in() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_sign_in", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        stack.age(20.0, 10.0).await?;
        for answer in [DISABLED, UNREADABLE, 404, 500, 503] {
            stack.answer.store(answer, SeqCst);
            // The person's message is taken as always.
            assert_eq!(stack.event("T1", direct_message()).await, StatusCode::OK);
            assert!(!stack.extend().await?, "{answer}");
            assert_eq!(stack.left().await?, 10.0, "{answer}");
            assert_eq!(
                stack.live().await?,
                (true, true),
                "{answer} never ends a link"
            );
        }
        // The next use after the service answers again.
        stack.answer.store(ACTIVE, SeqCst);
        assert_eq!(stack.event("T1", direct_message()).await, StatusCode::OK);
        assert!(stack.extended().await?);
        // No account at the service, then no service.
        stack.age(20.0, 10.0).await?;
        sqlx::query("UPDATE external_identities SET issuer='https://another.example'")
            .execute(&pool)
            .await?;
        assert!(!stack.extend().await?);
        // SAFETY: this process runs one test.
        unsafe { std::env::remove_var("STUDIO_OIDC_ISSUER") };
        assert!(!stack.extend().await?);
        assert_eq!(stack.live().await?, (true, true));
        Ok(())
    })
    .await
}

fn sync_roles(stack: &Stack) {
    // SAFETY: this process runs one test.
    unsafe {
        std::env::set_var("STUDIO_IDENTITY_ROLE_SYNC", "true");
        std::env::set_var(
            "STUDIO_BOOTSTRAP_ORGANIZATION_ID",
            stack.member.org_id.to_string(),
        );
        std::env::set_var("STUDIO_IDENTITY_MODE", "hosted");
    }
}

/// A member invited inside the instance has no role at the account site.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_role_sync_extends_a_member_invited_here() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_sync_invited", |pool| async move {
        let stack = Stack::start(pool).await?;
        sync_roles(&stack);
        stack.age(20.0, 10.0).await?;
        stack.answer.store(DISABLED, SeqCst);
        assert!(!stack.extend().await?);
        assert_eq!(stack.live().await?, (true, true));
        stack.answer.store(ACTIVE, SeqCst);
        assert!(stack.extend().await?);
        assert_eq!(stack.live().await?, (true, true));
        Ok(())
    })
    .await
}

async fn lose_every_role(stack: &Stack) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1")
        .bind(stack.member.actor_id)
        .execute(&stack.state.pool)
        .await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(stack.member.org_id)
        .execute(&stack.state.pool)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_role_sync_does_not_extend_a_member_without_a_role() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_sync_removed", |pool| async move {
        let stack = Stack::start(pool).await?;
        sync_roles(&stack);
        stack.age(20.0, 10.0).await?;
        lose_every_role(&stack).await?;
        assert!(!stack.extend().await?);
        assert_eq!(
            stack.live().await?,
            (true, true),
            "a refusal never ends the link"
        );
        Ok(())
    })
    .await
}

/// Losing one project keeps the link while another is readable; the lost one stays refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_member_who_lost_one_project_keeps_the_link() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_lost_project", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let member = &stack.member;
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other).bind(member.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other).bind(member.org_id).bind(member.actor_id).execute(&pool).await?;
        lose_every_role(&stack).await?;
        let mut tx = pool.begin().await?;
        stack.state.authz.grant_owner_in_tx(&mut tx, member.org_id, other, member.actor_id).await?;
        tx.commit().await?;
        stack.age(20.0, 10.0).await?;
        assert!(stack.extend().await?);
        assert_eq!(stack.live().await?, (true, true));
        assert!(crate::agent_access::active_grant(&stack.state, member.id, other).await.is_ok());
        assert!(crate::agent_access::active_grant(&stack.state, member.id, member.project_id).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_each_end_closes_both_records_and_says_why() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_ends", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let (org, actor) = (stack.member.org_id, stack.member.actor_id);
        for (reason, change, back) in [
            ("expired", "UPDATE agent_connections SET expires_at=now()-interval '1 minute' WHERE client_id='slack'", ""),
            ("max_age", "UPDATE agent_connections SET created_at=now()-interval '181 days',expires_at=now()-interval '1 day' WHERE client_id='slack'", ""),
            ("connection_revoked", "UPDATE agent_connections SET revoked_at=now() WHERE client_id='slack'", ""),
            ("suspended", "UPDATE memberships SET active=false", "UPDATE memberships SET active=true"),
        ] {
            stack.restore().await?;
            sqlx::query(change).execute(&pool).await?;
            crate::chat::prompts::lapse(&stack.state).await?;
            crate::chat::prompts::lapse(&stack.state).await?;
            assert_eq!(stack.live().await?, (false, false), "{reason}");
            assert_eq!(stack.reasons().await?, [reason]);
            let token: Option<String> = sqlx::query_scalar("SELECT token_hash FROM agent_connections WHERE id=$1")
                .bind(stack.member.id).fetch_one(&pool).await?;
            assert_eq!(token, None, "{reason}");
            let told: i64 = sqlx::query_scalar("WITH told AS (DELETE FROM chat_prompts WHERE kind='relink' RETURNING 1) SELECT count(*) FROM told").fetch_one(&pool).await?;
            assert_eq!(told, i64::from(reason != "suspended"), "{reason}");
            if !back.is_empty() {
                sqlx::query(back).execute(&pool).await?;
                crate::chat::prompts::lapse(&stack.state).await?;
                assert_eq!(stack.live().await?, (false, false), "a restored member links again");
            }
        }
        // An archived home project, as the worker finds it.
        stack.restore().await?;
        sqlx::query("UPDATE projects SET archived_at=now()").execute(&pool).await?;
        super::end_unusable(&stack.state, stack.link).await?;
        assert_eq!(stack.reasons().await?, ["project_archived"]);
        sqlx::query("UPDATE projects SET archived_at=NULL").execute(&pool).await?;
        // A good link is left alone without a reason, and ends with one.
        stack.restore().await?;
        super::end_unusable(&stack.state, stack.link).await?;
        assert_eq!(stack.live().await?, (true, true));
        // Linking again replaces it, through the real confirm.
        let url = super::offer(&stack.state, stack.install, "U1", None).await?.expect("offer");
        let token = url.split("chatLink=").nth(1).unwrap().to_owned();
        let user = studio_identity::auth::CurrentUser { user_id: actor, session_id: Uuid::new_v4() };
        let _ = super::confirm(axum::extract::State(stack.state.clone()), user, Json(super::Offer { token })).await?;
        assert_eq!(stack.reasons().await?, [super::REPLACED]);
        assert_eq!(stack.live().await?, (false, false));
        // Disconnecting the app ends the new link.
        let now = super::live(&pool, stack.install, "U1").await?.expect("linked again");
        let mut tx = pool.begin().await?;
        assert_eq!(crate::chat::setup::end_links(&mut tx, &[stack.install]).await?, 1);
        tx.commit().await?;
        let (reason, by): (String, Option<Uuid>) = sqlx::query_as("SELECT data->>'reason',actor_id FROM audit_events WHERE org_id=$1 AND action='chat_link.ended' AND data->>'link'=$2")
            .bind(org).bind(now.to_string()).fetch_one(&pool).await?;
        assert_eq!((reason.as_str(), by), (super::APP_DISCONNECTED, None));
        assert!(super::live(&pool, stack.install, "U1").await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_end_wins_over_an_extension() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_races", |pool| async move {
        let stack = Arc::new(Stack::start(pool.clone()).await?);
        let revoke = "UPDATE agent_connections SET revoked_at=now() WHERE client_id='slack'";
        for reason in [
            Some(super::DISCONNECTED_BY_MEMBER),
            Some(super::APP_DISCONNECTED),
            Some(super::REPLACED),
            None,
        ] {
            // The end is under way when the use arrives.
            stack.restore().await?;
            let mut tx = pool.begin().await?;
            match reason {
                Some(reason) => drop(super::end(&mut tx, &[stack.link], Some(reason)).await?),
                None => {
                    sqlx::query(revoke).execute(&mut *tx).await?;
                }
            }
            let use_it = tokio::spawn({
                let stack = stack.clone();
                async move { stack.extend().await }
            });
            tokio::time::sleep(Duration::from_millis(300)).await;
            tx.commit().await?;
            assert!(!use_it.await??, "{reason:?}");
            assert_eq!(stack.left().await?, 10.0, "{reason:?}");
            assert!(!stack.live().await?.1, "{reason:?}");
            // The use came first.
            stack.restore().await?;
            assert!(stack.extend().await?);
            let mut tx = pool.begin().await?;
            match reason {
                Some(reason) => drop(super::end(&mut tx, &[stack.link], Some(reason)).await?),
                None => {
                    sqlx::query(revoke).execute(&mut *tx).await?;
                }
            }
            tx.commit().await?;
            assert!(!stack.live().await?.1, "{reason:?}");
        }
        // `/hamster project` changes the same two rows. It is held open after it took the
        // connection, by the project it moves to, while an extension or an end arrives.
        let member = stack.member.clone();
        let second = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Second','second')")
            .bind(second)
            .bind(member.org_id)
            .execute(&pool)
            .await?;
        for (to, ends) in [(second, false), (member.project_id, true)] {
            stack.restore().await?;
            let mut hold = pool.begin().await?;
            sqlx::query("SELECT 1 FROM projects WHERE id=$1 FOR UPDATE")
                .bind(to)
                .execute(&mut *hold)
                .await?;
            let moving = tokio::spawn({
                let (pool, m) = (pool.clone(), member.clone());
                async move {
                    crate::chat::command::set_default_project(&pool, m.id, m.org_id, m.actor_id, to)
                        .await
                }
            });
            tokio::time::sleep(Duration::from_millis(300)).await;
            let other = tokio::spawn({
                let (pool, stack) = (pool.clone(), stack.clone());
                async move {
                    if !ends {
                        return stack.extend().await;
                    }
                    let mut tx = pool.begin().await?;
                    let ended = super::end(&mut tx, &[stack.link], Some(super::REPLACED)).await?;
                    tx.commit().await?;
                    Ok(ended.len() == 1)
                }
            });
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(!moving.is_finished() && !other.is_finished(), "both wait");
            hold.commit().await?;
            assert!(moving.await??, "project change, ends: {ends}");
            assert!(other.await??, "ends: {ends}");
            assert_eq!(stack.live().await?, (!ends, !ends));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_link_lost_in_use_raises_the_alarm() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_alarm", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let ended = |reason: &str| super::Ended {
            id: stack.link,
            install_id: stack.install,
            external_user_id: "U1".into(),
            actor_id: stack.member.actor_id,
            org_id: stack.member.org_id,
            reason: reason.into(),
        };
        assert!(
            !super::lost_in_use(&stack.state, &ended("expired")).await?,
            "no use"
        );
        let mut by_app = direct_message();
        by_app["app_id"] = json!("A1");
        assert_eq!(stack.event("T1", by_app).await, StatusCode::OK);
        assert!(
            !super::lost_in_use(&stack.state, &ended("expired")).await?,
            "an app wrote in the person's name"
        );
        assert_eq!(stack.event("T1", direct_message()).await, StatusCode::OK);
        assert!(super::lost_in_use(&stack.state, &ended("expired")).await?);
        assert!(!super::lost_in_use(&stack.state, &ended("max_age")).await?);
        stack.answer.store(DISABLED, SeqCst);
        assert!(!super::lost_in_use(&stack.state, &ended("expired")).await?);
        stack.answer.store(ACTIVE, SeqCst);
        sqlx::query("UPDATE chat_events SET received_at=now()-interval '4 days'")
            .execute(&pool)
            .await?;
        assert!(
            !super::lost_in_use(&stack.state, &ended("expired")).await?,
            "last used four days ago"
        );
        // A click counts as use too.
        assert_eq!(stack.click("T1", prompt_click()).await, StatusCode::OK);
        assert!(super::lost_in_use(&stack.state, &ended("expired")).await?);
        lose_every_role(&stack).await?;
        assert!(
            !super::lost_in_use(&stack.state, &ended("expired")).await?,
            "no access"
        );
        Ok(())
    })
    .await
}

/// The person's own message can find the expired link before the sweep does.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_alarm_also_runs_when_a_message_finds_the_expired_link() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("link_alarm_message", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        stack.age(30.0, -0.01).await?;
        let ended = super::Ended {
            id: stack.link,
            install_id: stack.install,
            external_user_id: "U1".into(),
            actor_id: stack.member.actor_id,
            org_id: stack.member.org_id,
            reason: "expired".into(),
        };
        assert_eq!(stack.event("T1", direct_message()).await, StatusCode::OK);
        assert!(
            !super::lost_in_use(&stack.state, &ended).await?,
            "a person who comes back after the end did not lose a link in use"
        );
        // They also wrote an hour ago, before the end.
        stack
            .run("UPDATE chat_events SET received_at=now()-interval '1 hour'")
            .await?;
        let asked = stack.asked.load(SeqCst);
        super::end_unusable(&stack.state, stack.link).await?;
        assert_eq!(stack.reasons().await?, ["expired"]);
        for _ in 0..50 {
            if stack.asked.load(SeqCst) > asked {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("the end was not checked for use")
    })
    .await
}

/// A suspension that ends the member's links does not see the one being confirmed.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_member_suspended_while_confirming_gets_no_link() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_confirm_suspend", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let url = super::offer(&stack.state, stack.install, "U2", None)
            .await?
            .expect("offer");
        let token = url.split("chatLink=").nth(1).unwrap().to_owned();
        // Held after the checks that come first, as another confirm would hold it.
        let mut hold = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("chat-link:{}:U2", stack.install))
            .execute(&mut *hold)
            .await?;
        let user = studio_identity::auth::CurrentUser {
            user_id: stack.member.actor_id,
            session_id: Uuid::new_v4(),
        };
        let state = stack.state.clone();
        let confirm = tokio::spawn(async move {
            super::confirm(
                axum::extract::State(state),
                user,
                Json(super::Offer { token }),
            )
            .await
            .map(|_| ())
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!confirm.is_finished());
        stack.run("UPDATE memberships SET active=false").await?;
        hold.commit().await?;
        assert!(matches!(confirm.await?, Err(super::AppError::Forbidden)));
        assert!(super::live(&pool, stack.install, "U2").await?.is_none());
        Ok(())
    })
    .await
}

const HOME_ONLY: &str = "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) SELECT i.org_id,l.actor_id,'slack','none' FROM chat_links l JOIN chat_installs i ON i.id=l.install_id";

/// Three days before the end, whatever the person chose about direct messages.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_everyone_is_told_once_before_their_link_ends() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_warn", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        for (name, choice, back) in [
            ("default", "SELECT 1", "SELECT 1"),
            ("Home only", HOME_ONLY, "DELETE FROM member_notification_profiles"),
            ("no direct messages", "UPDATE chat_links SET dm_prompts=false", "UPDATE chat_links SET dm_prompts=true"),
        ] {
            stack.run(choice).await?;
            stack.age(26.0, 3.5).await?;
            assert!(stack.sweep().await?.is_empty(), "{name}: too early");
            for (old, says) in [(27.5, "have not used Hamster"), (177.5, "everyone links again")] {
                stack.age(old, 2.5).await?;
                let sent = stack.sweep().await?;
                assert_eq!(sent.len(), 1, "{name}: {sent:?}");
                let body: std::collections::HashMap<_, _> = url::form_urlencoded::parse(sent[0].as_bytes()).into_owned().collect();
                assert!(body["text"].contains(says) && body["channel"] == "U1", "{name}: {body:?}");
                assert!(!sent[0].contains("chatLink"), "the message holds no link");
                let states: Vec<String> = sqlx::query_scalar("SELECT state FROM chat_prompts").fetch_all(&pool).await?;
                assert_eq!(states, ["closed"], "{name}: a reply under it is a new message");
                // Told already, so the end itself is quiet.
                let (day, before): (String, String) = sqlx::query_as("SELECT request_id,detail->>'before' FROM chat_prompts").fetch_one(&pool).await?;
                stack.age(if before == "unused" { 30.0 } else { 180.2 }, -0.1).await?;
                sqlx::query("UPDATE chat_prompts SET request_id=(SELECT (expires_at AT TIME ZONE 'UTC')::date::text FROM agent_connections WHERE id=$1) WHERE request_id=$2")
                    .bind(stack.member.id).bind(day).execute(&pool).await?;
                assert!(stack.sweep().await?.is_empty(), "{name}: told twice");
                assert_eq!(stack.live().await?, (false, false));
                stack.run("DELETE FROM chat_prompts").await?;
                stack.restore().await?;
            }
            // Not told before, as when the sign-in service was down: told at the end.
            stack.age(30.0, -0.1).await?;
            let sent = stack.sweep().await?;
            assert!(sent.len() == 1 && sent[0].contains("ended"), "{name}: {sent:?}");
            stack.run("DELETE FROM chat_prompts").await?;
            stack.restore().await?;
            stack.run(back).await?;
        }
        // A link that ended long ago, for a person who gets no direct messages.
        stack.run("UPDATE chat_links SET dm_prompts=false").await?;
        stack.age(40.0, -10.0).await?;
        assert!(stack.sweep().await?.is_empty());
        assert_eq!(stack.live().await?, (false, false));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_nobody_is_told_who_kept_or_lost_the_link() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_warn_none", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let lapse = || crate::chat::prompts::lapse(&stack.state);
        // Used after the message was recorded: not sent. Near the next end there is a new one.
        stack.age(27.5, 2.5).await?;
        lapse().await?;
        let recorded: i64 =
            sqlx::query_scalar("SELECT count(*) FROM chat_prompts WHERE state='open'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(recorded, 1);
        let home = json!({"type":"app_home_opened","user":"U1","channel":"D1","tab":"home"});
        assert_eq!(stack.event("T1", home).await, StatusCode::OK);
        assert!(stack.extended().await?);
        assert!(stack.sweep().await?.is_empty(), "used since");
        stack.age(50.0, 1.4).await?;
        assert_eq!(stack.sweep().await?.len(), 1, "the next period");

        for old in [27.5, 177.5] {
            for (name, change, back) in [
                (
                    "suspended",
                    "UPDATE memberships SET active=false",
                    "UPDATE memberships SET active=true",
                ),
                (
                    "disconnected",
                    "UPDATE chat_links SET revoked_at=now()",
                    "SELECT 1",
                ),
                (
                    "app disconnected",
                    "UPDATE chat_installs SET revoked_at=now()",
                    "UPDATE chat_installs SET revoked_at=NULL",
                ),
            ] {
                // Before the message is recorded, and after.
                for recorded in [false, true] {
                    stack.run("DELETE FROM chat_prompts").await?;
                    stack.restore().await?;
                    stack.age(old, 2.5).await?;
                    if recorded {
                        lapse().await?;
                    }
                    stack.run(change).await?;
                    assert!(
                        stack.sweep().await?.is_empty(),
                        "{name}, recorded: {recorded}"
                    );
                    stack.run(back).await?;
                }
            }
            stack.run("DELETE FROM chat_prompts").await?;
            stack.restore().await?;
            stack.age(old, 2.5).await?;
            stack.answer.store(DISABLED, SeqCst);
            assert!(stack.sweep().await?.is_empty(), "cannot sign in");
            stack.answer.store(ACTIVE, SeqCst);
        }
        // Removed: no role is left.
        for old in [27.5, 177.5] {
            stack.run("DELETE FROM chat_prompts").await?;
            stack.age(old, 2.5).await?;
            lose_every_role(&stack).await?;
            assert!(stack.sweep().await?.is_empty(), "removed");
        }
        Ok(())
    })
    .await
}

/// At the end too, nobody is offered a link they cannot use.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_end_is_told_only_to_a_person_who_can_link_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_end_told", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let end = || async {
            stack.run("DELETE FROM chat_prompts").await?;
            stack.restore().await?;
            stack.age(30.0, -0.1).await?;
            let sent = stack.sweep().await?;
            anyhow::ensure!(stack.live().await? == (false, false), "the link ended");
            anyhow::Ok(sent.len())
        };
        assert_eq!(end().await?, 1);
        stack.answer.store(DISABLED, SeqCst);
        assert_eq!(end().await?, 0, "cannot sign in");
        // No answer is no reason to stay silent: the next try sends it.
        stack.answer.store(503, SeqCst);
        assert_eq!(end().await?, 0, "no answer yet");
        stack.answer.store(ACTIVE, SeqCst);
        stack
            .run("UPDATE chat_prompts SET updated_at=now()-interval '1 hour'")
            .await?;
        assert_eq!(stack.sweep().await?.len(), 1);
        // Silent until the last of five tries: sent then, once.
        stack.answer.store(503, SeqCst);
        assert_eq!(end().await?, 0, "first try");
        for (attempt, sent) in [(2, 0), (3, 0), (4, 0), (5, 1), (6, 0)] {
            stack
                .run("UPDATE chat_prompts SET updated_at=now()-interval '1 hour'")
                .await?;
            assert_eq!(stack.sweep().await?.len(), sent, "try {attempt}");
        }
        // The early message is never sent without an answer.
        stack.run("DELETE FROM chat_prompts").await?;
        stack.restore().await?;
        stack.age(27.5, 2.5).await?;
        for _ in 0..7 {
            assert!(stack.sweep().await?.is_empty());
            stack
                .run("UPDATE chat_prompts SET updated_at=now()-interval '1 hour'")
                .await?;
        }
        stack.answer.store(ACTIVE, SeqCst);
        stack
            .run("UPDATE external_identities SET issuer='https://another.example'")
            .await?;
        assert_eq!(end().await?, 1, "no account at the sign-in service");
        // SAFETY: this process runs one test.
        unsafe { std::env::remove_var("STUDIO_OIDC_ISSUER") };
        assert_eq!(end().await?, 1, "no sign-in service");
        lose_every_role(&stack).await?;
        assert_eq!(end().await?, 0, "removed");
        Ok(())
    })
    .await
}

/// A Studio from before these messages would send the early one as "your link ended".
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_earlier_version_leaves_the_early_message_alone() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_warn_earlier", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        // What every earlier version looks for, before anything else it checks.
        let seen = || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chat_prompts WHERE state='open' AND message_ts IS NULL AND NOT detail ?| array['quiet','summary']").fetch_one(&pool);
        for old in [27.5, 177.5] {
            stack.run("DELETE FROM chat_prompts").await?;
            stack.age(old, 2.5).await?;
            crate::chat::prompts::lapse(&stack.state).await?;
            assert_eq!(seen().await?, 0);
            // A try of this version that failed leaves it so.
            stack.posting.store(REFUSES, SeqCst);
            assert!(crate::chat::prompts::post_next(&stack.state).await?);
            stack.posting.store(POSTS, SeqCst);
            assert_eq!(seen().await?, 0);
            stack.run("UPDATE chat_prompts SET updated_at=now()-interval '1 hour'").await?;
            assert_eq!(stack.sweep().await?.len(), 1);
        }
        Ok(())
    })
    .await
}

/// A message that cannot be sent ends, though it is `quiet`.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_early_message_is_not_tried_for_ever() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_warn_cap", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        stack.age(27.5, 2.5).await?;
        crate::chat::prompts::lapse(&stack.state).await?;
        stack
            .run("UPDATE chat_prompts SET attempts=5,updated_at=now()-interval '1 hour'")
            .await?;
        // One sweep: of two at once, one can take the message before the other ends it.
        assert!(!crate::chat::prompts::post_next(&stack.state).await?);
        let state: String = sqlx::query_scalar("SELECT state FROM chat_prompts")
            .fetch_one(&pool)
            .await?;
        assert_eq!(state, "closed");
        Ok(())
    })
    .await
}

/// A try that failed is repeated. One whose answer was lost is not sent again.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_retry_never_tells_a_person_twice() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_warn_retry", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let later = "UPDATE chat_prompts SET updated_at=now()-interval '1 hour'";
        for (name, posting, answer) in [
            ("refused", REFUSES, ACTIVE),
            ("no sign-in answer", POSTS, 503),
            ("answer lost", LOSES_ANSWER, ACTIVE),
        ] {
            stack.run("DELETE FROM chat_prompts").await?;
            stack.age(27.5, 2.5).await?;
            stack.posting.store(posting, SeqCst);
            stack.answer.store(answer, SeqCst);
            crate::chat::prompts::lapse(&stack.state).await?;
            crate::chat::prompts::post_next(&stack.state).await?;
            stack.posting.store(POSTS, SeqCst);
            stack.answer.store(ACTIVE, SeqCst);
            stack.run(later).await?;
            crate::chat::prompts::post_next(&stack.state).await?;
            stack.run(later).await?;
            let sent = stack.sweep().await?;
            assert_eq!(sent.len(), 1, "{name}: {sent:?}");
            let (state, ts): (String, Option<String>) =
                sqlx::query_as("SELECT state,message_ts FROM chat_prompts")
                    .fetch_one(&pool)
                    .await?;
            assert_eq!((state.as_str(), ts.is_some()), ("closed", true), "{name}");
        }
        Ok(())
    })
    .await
}

/// What each message says, when it is not sent, and its button.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_messages_about_the_end_are_true_when_they_are_sent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("link_messages", |pool| async move {
        let stack = Stack::start(pool.clone()).await?;
        let install = stack.install().await?;
        let day = |left: i64| chrono::Utc::now() + chrono::Duration::days(left);
        let prompt = |before: &str, left: i64| crate::chat::prompts::Prompt {
            id: Uuid::new_v4(),
            install: stack.install,
            user: "U1".into(),
            kind: "relink".into(),
            target: stack.link,
            request: day(left).format("%Y-%m-%d").to_string(),
            detail: if before.is_empty() { json!({}) } else { json!({"before": before}) },
            state: "open".into(),
        };
        let say = |p| {
            let (state, install) = (stack.state.clone(), install.clone());
            async move { super::ending(&state, &install, &p).await }
        };
        stack.age(27.0, 3.0).await?;
        let (text, buttons) = say(prompt("unused", 3)).await?.expect("sent");
        assert_eq!(text, format!("Your Slack link to Hamster ends on {}, because you have not used Hamster here for a while. To keep it, press the button or open my Home tab.", day(3).format("%-d %B")));
        assert_eq!(buttons, [json!({"id": "keep", "label": "Keep my link"})]);
        assert!(say(prompt("max_age", 3)).await?.is_none(), "not its last day");
        assert!(say(prompt("", 3)).await?.is_none(), "the link did not end");
        let old = |version| {
            let (state, mut install, p) = (stack.state.clone(), install.clone(), prompt("unused", 3));
            install.app_version = version;
            async move { super::ending(&state, &install, &p).await }
        };
        let (text, buttons) = old(5).await?.expect("sent");
        assert!(text.ends_with("To keep it, press the button.") && buttons.len() == 1);
        let (text, buttons) = old(4).await?.expect("sent");
        assert!(text.ends_with("To keep it, send me any message.") && buttons.is_empty());
        stack.answer.store(DISABLED, SeqCst);
        assert!(say(prompt("unused", 3)).await?.is_none(), "Home would not keep it");
        stack.answer.store(503, SeqCst);
        assert!(say(prompt("unused", 3)).await.is_err(), "no answer: asked again later");
        stack.answer.store(ACTIVE, SeqCst);
        stack.age(5.0, 25.0).await?;
        assert!(say(prompt("unused", 3)).await?.is_none(), "used since");
        stack.age(177.0, 3.0).await?;
        assert!(say(prompt("unused", 3)).await?.is_none(), "Home cannot keep it");
        let (text, buttons) = say(prompt("max_age", 3)).await?.expect("sent");
        assert_eq!(text, format!("Your Slack link to Hamster ends on {}. For safety, everyone links again every 180 days.", day(3).format("%-d %B")));
        assert_eq!(buttons, [json!({"id": "link", "label": "Link again"})]);
        let mut by_hand = install.clone();
        by_hand.app_version = 4;
        let (text, buttons) = super::ending(&stack.state, &by_hand, &prompt("max_age", 3)).await?.expect("sent");
        assert!(text.ends_with("Send me any message after that day and I will give you a new link.") && buttons.is_empty());

        // The button, on the message as it was posted.
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail,conversation_id,message_ts) VALUES($1,$2,'U1','relink',$3,$4,'{\"before\":\"max_age\"}','D1','5.5')")
            .bind(id).bind(stack.install).bind(stack.link).bind(prompt("max_age", 3).request).execute(&pool).await?;
        let press_option = |event: &'static str, option: &'static str| {
            let (state, install) = (stack.state.clone(), install.clone());
            let click = crate::chat::prompts::Click {
                user: "U1".into(),
                conversation: "D1".into(),
                message_ts: "5.5".into(),
                prompt: id,
                option: option.into(),
            };
            async move { crate::chat::prompts::click(&state, &install, click, event).await }
        };
        let press = |event| press_option(event, "link");
        // "Keep my link": kept, could not be kept, and already at its last day.
        for (old, left, answer, says) in [
            (27.0, 3.0, ACTIVE, format!("It now ends on {}.", day(30).format("%-d %B"))),
            (27.0, 3.0, DISABLED, "could not keep your link".into()),
            (177.0, 3.0, ACTIVE, format!("It now ends on {}.", day(3).format("%-d %B"))),
        ] {
            stack.age(old, left).await?;
            stack.answer.store(answer, SeqCst);
            press_option("keep", "keep").await?;
            let (method, body) = stack.slack.lock().unwrap().last().unwrap().clone();
            let body: std::collections::HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            assert!(!body.contains_key("thread_ts"), "hidden in the thread: {body:?}");
            assert!(method == "chat.postEphemeral" && format!("{body:?}").contains(&says), "{body:?}");
        }
        stack.answer.store(ACTIVE, SeqCst);
        stack.slack.lock().unwrap().clear();
        press("one").await?;
        press("two").await?;
        let said: Vec<String> = stack.slack.lock().unwrap().iter().map(|(_, body)| body.clone()).collect();
        assert!(said[0].contains("chatLink") && said[1].contains("a moment ago"), "{said:?}");
        assert!(stack.slack.lock().unwrap().iter().all(|(method, _)| method == "chat.postEphemeral"));
        assert!(said.iter().all(|body| !body.contains("thread_ts")), "hidden in the thread: {said:?}");
        let offers: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_link_offers").fetch_one(&pool).await?;
        assert_eq!((offers, stack.live().await?), (1, (true, true)), "pressing changes no link");
        // The link ended before the press: the button still works.
        let mut tx = pool.begin().await?;
        super::end(&mut tx, &[stack.link], Some("max_age")).await?;
        sqlx::query("DELETE FROM chat_link_offers").execute(&mut *tx).await?;
        tx.commit().await?;
        let (text, _) = say(prompt("", 0)).await?.expect("sent");
        assert_eq!(text, "Your Slack link to Hamster ended. Send me any message and I will give you a new link.");
        assert!(say(prompt("max_age", 3)).await?.is_none(), "already ended");
        press("three").await?;
        assert!(stack.slack.lock().unwrap().last().unwrap().1.contains("chatLink"));
        // Linked again already.
        let again = crate::agent_access::create_internal(&stack.state, stack.member.actor_id, stack.member.project_id, "slack", "Slack").await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U1',$3,$4)")
            .bind(Uuid::new_v4()).bind(stack.install).bind(stack.member.actor_id).bind(again.id).execute(&pool).await?;
        press("four").await?;
        assert!(stack.slack.lock().unwrap().last().unwrap().1.contains("already linked again"));
        assert!(say(prompt("", 0)).await?.is_none());
        Ok(())
    })
    .await
}
