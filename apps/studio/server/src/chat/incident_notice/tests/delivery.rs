//! Incident notices end to end against a local Slack and Signals: PostgreSQL, the event reader,
//! the DM and channel workers, and what Slack was asked to show.

use super::*;
use crate::{
    chat::{alignment, prompts},
    signal_discovery::incident_reader,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{StatusCode, Uri},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use tokio::sync::Semaphore;

const TENANT: &str = "repository-tenant";
const BACKEND: &str = "repository-key";

#[derive(Clone)]
struct Stub {
    /// Slack calls it accepted: (method, body).
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    /// Signals events of the project, oldest first: (event id, incident).
    events: Arc<Mutex<Vec<(Uuid, Value)>>>,
    /// Slack refuses everything with its own `internal_error`.
    outage: Arc<AtomicBool>,
    /// Hamster is no longer a member of the channel.
    removed: Arc<AtomicBool>,
    /// Slack answers that a message it is asked to edit is gone.
    gone: Arc<AtomicBool>,
    /// Reads of the project's events, without reads of their head.
    reads: Arc<AtomicUsize>,
    /// While set, a post or edit waits for `gate` after adding a permit to `arrived`.
    hold: Arc<AtomicBool>,
    arrived: Arc<Semaphore>,
    gate: Arc<Semaphore>,
}

impl Stub {
    async fn start() -> anyhow::Result<Self> {
        let stub = Self {
            calls: Arc::default(),
            events: Arc::default(),
            outage: Arc::default(),
            removed: Arc::default(),
            gone: Arc::default(),
            reads: Arc::default(),
            hold: Arc::default(),
            arrived: Arc::new(Semaphore::new(0)),
            gate: Arc::new(Semaphore::new(0)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let app = Router::new().fallback(answer).with_state(stub.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &origin);
            std::env::set_var("STUDIO_SIGNALS_URL", &origin);
            std::env::set_var("STUDIO_HARNESS_URL", &origin);
            std::env::set_var(
                "STUDIO_SECRETS_KEYS",
                "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            );
        }
        Ok(stub)
    }

    /// Bodies of the accepted calls of `method` to one conversation, in order.
    fn sent(&self, method: &str, conversation: &str) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, body)| name == method && body["channel"] == conversation)
            .map(|(_, body)| body.to_string())
            .collect()
    }

    /// What a person sees now in a conversation with one message: its last post or edit.
    fn shown(&self, conversation: &str) -> String {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(name, body)| name.starts_with("chat.") && body["channel"] == conversation)
            .map(|(_, body)| body.to_string())
            .unwrap_or_default()
    }

    /// The conversations whose message does not show `count` incidents.
    fn missing(&self, count: usize, conversations: &[&'static str]) -> Vec<&'static str> {
        let title = format!("{count} production incidents opened");
        let lacks = |c: &&&'static str| !self.shown(c).contains(&title);
        conversations.iter().filter(lacks).copied().collect()
    }

    fn opens(&self, incident: Value) {
        self.events.lock().unwrap().push((Uuid::new_v4(), incident));
    }
}

fn parsed(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap_or_else(|_| {
        let pairs = url::form_urlencoded::parse(body).map(|(name, value)| {
            let value = serde_json::from_str(&value).unwrap_or(Value::String(value.into_owned()));
            (name.into_owned(), value)
        });
        Value::Object(pairs.collect())
    })
}

async fn answer(State(stub): State<Stub>, uri: Uri, body: Bytes) -> (StatusCode, Json<Value>) {
    if uri.path().starts_with("/v1/") {
        return signals(&stub, &uri);
    }
    let method = uri.path().trim_start_matches('/').to_owned();
    let body = parsed(&body);
    if stub.outage.load(SeqCst) {
        let refused = json!({"ok": false, "error": "internal_error"});
        return (StatusCode::OK, Json(refused));
    }
    // A DM is addressed to the person and lands in their DM conversation.
    let channel = body["channel"].as_str().unwrap_or_default().to_owned();
    let conversation = match channel.strip_prefix('U') {
        Some(user) => format!("D{user}"),
        None => channel,
    };
    let mut recorded = body.clone();
    recorded["channel"] = json!(conversation);
    // Recorded only once Slack takes it: a caller that stops while it waits sent nothing.
    if matches!(method.as_str(), "chat.postMessage" | "chat.update") && stub.hold.load(SeqCst) {
        stub.arrived.add_permits(1);
        stub.gate.acquire().await.expect("gate").forget();
    }
    if method == "chat.update" && stub.gone.load(SeqCst) {
        let refused = json!({"ok": false, "error": "message_not_found"});
        return (StatusCode::OK, Json(refused));
    }
    let ts = {
        let mut calls = stub.calls.lock().unwrap();
        calls.push((method.clone(), recorded));
        format!("1700000000.{:06}", calls.len())
    };
    let reply = match method.as_str() {
        "conversations.info" => json!({"ok": true, "channel": {
            "id": conversation, "name": "ops", "is_private": true, "is_archived": false,
            "is_member": !stub.removed.load(SeqCst), "is_shared": false, "is_ext_shared": false,
            "is_org_shared": false, "is_pending_ext_shared": false}}),
        "conversations.members" => json!({"ok": true, "members": ["UBOT", "UOWNER"],
            "response_metadata": {"next_cursor": ""}}),
        "users.info" => {
            json!({"ok": true, "user": {"id": body["user"], "is_bot": body["user"] == "UBOT"}})
        }
        "conversations.history" => {
            let calls = stub.calls.lock().unwrap();
            let messages: Vec<Value> = calls
                .iter()
                .filter(|(name, sent)| {
                    name == "chat.postMessage" && sent["channel"] == conversation
                })
                .map(|(_, sent)| json!({"ts": "1700000000.000001", "metadata": sent["metadata"]}))
                .collect();
            json!({"ok": true, "messages": messages})
        }
        "chat.update" => json!({"ok": true, "ts": body["ts"]}),
        _ => json!({"ok": true, "channel": conversation, "ts": ts}),
    };
    (StatusCode::OK, Json(reply))
}

fn signals(stub: &Stub, uri: &Uri) -> (StatusCode, Json<Value>) {
    let events = stub.events.lock().unwrap();
    let query = uri.query().unwrap_or_default();
    let ok = |body: Value| (StatusCode::OK, Json(body));
    let missing = (StatusCode::NOT_FOUND, Json(json!({"error": "not found"})));
    let last = events
        .last()
        .map(|(id, _)| id.to_string())
        .unwrap_or_default();
    if let Some(id) = uri.path().strip_prefix("/v1/incidents/") {
        return match events.iter().find(|(_, incident)| incident["id"] == id) {
            Some((_, incident)) => ok(incident.clone()),
            None => missing,
        };
    }
    if query.contains("head=true") {
        return ok(json!({"items": [], "next_cursor": last}));
    }
    stub.reads.fetch_add(1, SeqCst);
    let after = url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == "after")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let start = match events.iter().position(|(id, _)| id.to_string() == after) {
        Some(at) => at + 1,
        None if after.is_empty() => 0,
        None => return missing,
    };
    let items: Vec<Value> = events[start..]
        .iter()
        .map(|(id, incident)| {
            json!({"event_id": id, "tenant_id": TENANT, "project_id": BACKEND,
                "event_type": "signal.incident.opened.v1", "occurred_at": "2026-12-22T10:00:00Z",
                "payload": {"incident_id": incident["id"], "service": incident["service"]}})
        })
        .collect();
    ok(json!({"items": items, "next_cursor": if items.is_empty() { after } else { last }}))
}

struct World {
    state: AppState,
    stub: Stub,
    owner: Grant,
    editor: Grant,
    app: Uuid,
}

/// An org admin and an editor who added a production application, both linked to Slack, and the
/// private channel C1 chosen for incidents.
async fn world(pool: &PgPool) -> anyhow::Result<World> {
    let stub = Stub::start().await?;
    crate::variables::sealed::register(pool);
    alignment::clear_health_cache();
    let state = events::state_for(pool.clone()).await?;
    let (owner, editor) = events::decider_and_editor(&state).await?;
    let app = install(pool, owner.org_id, owner.project_id).await?;
    let token = crate::variables::secret_store::store(app, Uuid::new_v4(), "xoxb-test").await?;
    sqlx::query(
        "UPDATE chat_installs SET token_reference=$2,app_id='A1',app_version=$3 WHERE id=$1",
    )
    .bind(app)
    .bind(token)
    .bind(crate::chat::slack::MANIFEST_VERSION)
    .execute(pool)
    .await?;
    link(pool, app, "UOWNER", &owner).await?;
    link(pool, app, "UEDITOR", &editor).await?;
    application(pool, owner.project_id, &editor, "production", false).await?;
    sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C1','ops')")
        .bind(app).bind(owner.project_id).execute(pool).await?;
    Ok(World {
        state,
        stub,
        owner,
        editor,
        app,
    })
}

impl World {
    async fn opens(&self, environment: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        notify(
            &self.state,
            self.owner.org_id,
            self.owner.project_id,
            &incident(id, environment),
        )
        .await?;
        Ok(id)
    }

    /// Runs the DM and channel workers until neither finds work.
    async fn work(&self) -> anyhow::Result<()> {
        for _ in 0..20 {
            let mut busy = prompts::post_next(&self.state).await?;
            busy |= prompts::refresh_next(&self.state).await?;
            // A step that returns its error is logged by the lane, and the lane goes on.
            busy |= post_channel_next(&self.state).await.unwrap_or(true);
            if !busy {
                break;
            }
        }
        Ok(())
    }

    /// An hour passes for every retry delay and lease; the storm window stays where it is.
    async fn wait(&self) -> anyhow::Result<()> {
        alignment::clear_health_cache();
        sqlx::query("UPDATE chat_prompts SET updated_at=updated_at-interval '1 hour'")
            .execute(&self.state.pool)
            .await?;
        sqlx::query("UPDATE chat_channel_posts SET next_attempt_at=next_attempt_at-interval '1 hour',claimed_until=claimed_until-interval '1 hour'")
            .execute(&self.state.pool)
            .await?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_repository_project_without_a_stored_scope_is_told() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("incident_bound_project", |pool| async move {
        let world = world(&pool).await?;
        let (org, project) = (world.owner.org_id, world.owner.project_id);
        // SAFETY: as in Stub::start.
        unsafe {
            std::env::set_var(
                "STUDIO_BACKEND_CREDENTIALS_JSON",
                json!({BACKEND: {"organizationId": org, "tenantId": TENANT,
                    "repo": "/repositories/app.git", "signalsToken": "repository-operator"}})
                .to_string(),
            );
        }
        sqlx::query("UPDATE projects SET backend_tenant_id=$2,backend_project_id=$3 WHERE id=$1")
            .bind(project)
            .bind(TENANT)
            .bind(BACKEND)
            .execute(&pool)
            .await?;
        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM project_telemetry_scopes")
            .fetch_one(&pool)
            .await?;
        assert_eq!(stored, 0);
        let opened = |id: Uuid| {
            let mut incident = incident(id, "production");
            incident["tenant_id"] = json!(TENANT);
            incident["project_id"] = json!(BACKEND);
            incident
        };
        // The next read of the project is due.
        let due = || async {
            sqlx::query("UPDATE signals_event_cursors SET claimed_until=NULL")
                .execute(&pool)
                .await
        };
        // An incident from before the project is read is not told.
        world.stub.opens(opened(Uuid::new_v4()));
        incident_reader::pass(&world.state).await?;
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        world.stub.opens(opened(first));
        world.stub.opens(opened(second));
        incident_reader::pass(&world.state).await?;
        assert_eq!(
            notices(&pool).await?,
            [("UEDITOR".into(), 2), ("UOWNER".into(), 2)]
        );
        // Another server's pass right after does not read the project again.
        let reads = world.stub.reads.load(SeqCst);
        incident_reader::pass(&world.state).await?;
        assert_eq!(world.stub.reads.load(SeqCst), reads);
        world.work().await?;
        for conversation in ["DOWNER", "DEDITOR", "C1"] {
            assert!(
                world
                    .stub
                    .shown(conversation)
                    .contains("2 production incidents opened"),
                "{conversation}"
            );
        }

        // Signals is replaced and no longer knows the cursor: reading starts again at its head,
        // so the next incident is told.
        world.stub.events.lock().unwrap().clear();
        world.stub.opens(opened(Uuid::new_v4()));
        due().await?;
        incident_reader::pass(&world.state).await?;
        world.stub.opens(opened(Uuid::new_v4()));
        due().await?;
        incident_reader::pass(&world.state).await?;
        assert_eq!(
            notices(&pool).await?,
            [("UEDITOR".into(), 3), ("UOWNER".into(), 3)]
        );
        Ok(())
    })
    .await
}

/// A platform job's failure as Signals reports it, with text no message may show.
fn job_failure(id: Uuid, scope: &str, service: &str, error_type: &str) -> Value {
    json!({"id": id.to_string(), "scope": scope, "environment": "production", "status": "open",
        "tenant_id": TENANT, "project_id": BACKEND, "service": service, "kind": "service.error",
        "opened_at": "2026-12-22T10:00:00Z", "message": "secret text", "summary": "secret text",
        "evidence": {"product": {"errors": [{"error_type": error_type, "message": "secret text",
            "stacktrace": "secret text"}]}}})
}

/// The next incident starts a new message instead of joining the last one.
async fn past_the_storm(pool: &PgPool) -> anyhow::Result<()> {
    for table in ["chat_prompts", "chat_channel_posts"] {
        sqlx::query(&format!("UPDATE {table} SET created_at=created_at-interval '1 hour',detail=jsonb_set(detail,'{{postedAt}}',to_jsonb(now()-interval '1 hour'))"))
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_two_routes_tell_their_people_in_an_ordinary_project() -> anyhow::Result<()> {
    two_routes("incident_two_routes", false).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_two_routes_tell_their_people_with_own_signals() -> anyhow::Result<()> {
    two_routes("incident_two_routes_own", true).await
}

/// The same product failures are told the same way, wherever the project's Signals is.
async fn two_routes(schema: &'static str, own_signals: bool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated(schema, |pool| async move {
        let world = world(&pool).await?;
        let (org, project) = (world.owner.org_id, world.owner.project_id);
        let signals = std::env::var("STUDIO_SIGNALS_URL")?;
        let mut grant = json!({"organizationId": org, "tenantId": TENANT,
            "repo": "/repositories/app.git", "signalsToken": "fixture-operator"});
        if own_signals {
            grant["signalsConnection"] =
                json!({"studioProjectId": project, "url": signals, "token": "fixture-own"});
        }
        // SAFETY: as in Stub::start.
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({BACKEND: grant}).to_string());
        }
        sqlx::query("UPDATE projects SET backend_tenant_id=$2,backend_project_id=$3 WHERE id=$1")
            .bind(project)
            .bind(TENANT)
            .bind(BACKEND)
            .execute(&pool)
            .await?;
        // Neither of them could be reached: one has no Slack account, one cannot read the project.
        let stranger = outsider(&pool, &world.owner).await?;
        link(&pool, world.app, "USTRANGER", &stranger).await?;
        let unlinked = outsider(&pool, &world.owner).await?;
        let route = |service: &str, channel: bool| {
            json!({"service": service, "channel": channel, "people":
                [world.owner.actor_id, world.editor.actor_id, stranger.actor_id, unlinked.actor_id]})
        };
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,routes) VALUES($1,$2)")
            .bind(project)
            .bind(json!([route("platform-lifecycle", true), route("platform-billing", false)]))
            .execute(&pool)
            .await?;
        // The next pass is a restarted server's: it knows only what the database holds.
        let pass = || async {
            sqlx::query("UPDATE signals_event_cursors SET claimed_until=NULL")
                .execute(&pool)
                .await?;
            incident_reader::pass(&world.state).await?;
            world.work().await?;
            anyhow::Ok(())
        };
        let posts = |conversation: &str| world.stub.sent("chat.postMessage", conversation).len();
        let everywhere = || ["DOWNER", "DEDITOR", "DSTRANGER", "C1"].map(posts);

        // Turned on while an incident is open: it is not told, then or later.
        let failure = |scope, service, error_type| job_failure(Uuid::new_v4(), scope, service, error_type);
        world.stub.opens(failure("product", "platform-lifecycle", "workspace_setup_failed"));
        pass().await?;
        pass().await?;
        assert_eq!(everywhere(), [0; 4]);

        // One message for each person who can be reached, and one post in the channel.
        world.stub.opens(failure("product", "platform-lifecycle", "workspace_setup_failed"));
        pass().await?;
        assert_eq!(everywhere(), [1, 1, 0, 1]);
        pass().await?;
        // The pass stopped after telling them and before it saved how far it read.
        let first = world.stub.events.lock().unwrap()[0].0.to_string();
        sqlx::query("UPDATE signals_event_cursors SET cursor=$1")
            .bind(first)
            .execute(&pool)
            .await?;
        pass().await?;
        assert_eq!(everywhere(), [1, 1, 0, 1], "told again");
        for conversation in ["DOWNER", "DEDITOR", "C1"] {
            let shown = world.stub.shown(conversation);
            assert!(!shown.contains("secret"), "{conversation}: {shown}");
        }
        assert!(
            world.stub.shown("DOWNER").contains("Workspace setup failed in `platform-lifecycle` (production)"),
            "{}",
            world.stub.shown("DOWNER")
        );

        // Past the storm window, a route without the channel posts only to its people. What opened
        // while no server ran is told too.
        past_the_storm(&pool).await?;
        world.stub.opens(failure("product", "platform-billing", "billing_step_failed"));
        pass().await?;
        assert_eq!(everywhere(), [2, 2, 0, 1]);
        assert!(world.stub.shown("DEDITOR").contains("Billing step failed in `platform-billing`"));

        // Only product failures in production are told.
        past_the_storm(&pool).await?;
        for scope in ["system", "inference"] {
            world.stub.opens(failure(scope, "platform-lifecycle", "workspace_setup_failed"));
        }
        let mut staging = failure("product", "platform-lifecycle", "workspace_setup_failed");
        staging["environment"] = json!("staging");
        world.stub.opens(staging);
        pass().await?;
        assert_eq!(everywhere(), [2, 2, 0, 1]);

        // A service without a route keeps the usual destinations: the admin, whoever added the
        // application, and the channel.
        world.stub.opens(failure("product", "shop", "workspace_setup_failed"));
        pass().await?;
        assert_eq!(everywhere(), [3, 3, 0, 2]);
        assert!(world.stub.shown("DOWNER").contains("`workspace_setup_failed` in `shop`"));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_incident_during_the_first_post_shows_everywhere() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_during_post", |pool| async move {
        let world = world(&pool).await?;
        sqlx::query("UPDATE chat_links SET dm_prompts=false WHERE external_user_id='UEDITOR'")
            .execute(&pool)
            .await?;
        let first = world.opens("production").await?;
        world.stub.hold.store(true, SeqCst);
        let (dm, post) = (world.state.clone(), world.state.clone());
        let dm = tokio::spawn(async move { prompts::post_next(&dm).await });
        let post = tokio::spawn(async move { post_channel_next(&post).await });
        // Both messages are on their way to Slack with one incident when the second opens.
        world.stub.arrived.acquire_many(2).await?.forget();
        world.opens("production").await?;
        world.stub.hold.store(false, SeqCst);
        world.stub.gate.add_permits(2);
        assert!(dm.await?? && post.await??);
        world.work().await?;
        assert_eq!(world.stub.missing(2, &["DOWNER", "C1"]), [""; 0]);
        for conversation in ["DOWNER", "C1"] {
            let shown = world.stub.shown(conversation);
            assert!(
                !shown.contains(&first.to_string()),
                "{conversation} links one incident: {shown}"
            );
            assert_eq!(
                world.stub.sent("chat.postMessage", conversation).len(),
                1,
                "{conversation}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_long_slack_outage_loses_no_incident() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_outage", |pool| async move {
        let world = world(&pool).await?;
        world.stub.outage.store(true, SeqCst);
        world.opens("production").await?;
        // The DM already failed as often as other prompts may.
        sqlx::query("UPDATE chat_prompts SET attempts=5")
            .execute(&pool)
            .await?;
        for _ in 0..8 {
            world.wait().await?;
            world.work().await?;
        }
        // Still down after the storm window: the waiting message takes this one too.
        sqlx::query("UPDATE chat_prompts SET created_at=created_at-interval '11 minutes'")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE chat_channel_posts SET created_at=created_at-interval '11 minutes'")
            .execute(&pool)
            .await?;
        world.opens("production").await?;
        world.stub.outage.store(false, SeqCst);
        world.wait().await?;
        world.work().await?;
        let everyone = ["DOWNER", "DEDITOR", "C1"];
        assert_eq!(world.stub.missing(2, &everyone), [""; 0]);
        for conversation in everyone {
            let posts = world.stub.sent("chat.postMessage", conversation).len();
            assert_eq!(posts, 1, "{conversation}");
        }
        // An outage while the count is edited loses nothing either.
        world.stub.outage.store(true, SeqCst);
        world.opens("production").await?;
        for _ in 0..8 {
            world.wait().await?;
            world.work().await?;
        }
        world.stub.outage.store(false, SeqCst);
        world.wait().await?;
        world.work().await?;
        assert_eq!(world.stub.missing(3, &everyone), [""; 0]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_person_who_lost_access_gets_no_message_and_no_update() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_lost_access", |pool| async move {
        let world = world(&pool).await?;
        let member = |active: bool| {
            sqlx::query("UPDATE memberships SET active=$2 WHERE user_id=$1")
                .bind(world.editor.actor_id)
                .bind(active)
                .execute(&pool)
        };
        world.opens("production").await?;
        world.work().await?;
        assert_eq!(world.stub.sent("chat.postMessage", "DEDITOR").len(), 1);
        // The second incident is queued for both; the editor leaves before the edit.
        world.opens("production").await?;
        member(false).await?;
        world.work().await?;
        assert!(
            world
                .stub
                .shown("DOWNER")
                .contains("2 production incidents opened")
        );
        assert!(
            world.stub.sent("chat.update", "DEDITOR").is_empty(),
            "{}",
            world.stub.shown("DEDITOR")
        );

        // A first message queued before the access was lost is not sent either.
        member(true).await?;
        sqlx::query("UPDATE chat_prompts SET state='closed',created_at=now()-interval '1 hour'")
            .execute(&pool)
            .await?;
        world.opens("production").await?;
        assert_eq!(
            notices(&pool)
                .await?
                .iter()
                .filter(|(user, _)| user == "UEDITOR")
                .count(),
            2
        );
        member(false).await?;
        world.work().await?;
        assert_eq!(world.stub.sent("chat.postMessage", "DEDITOR").len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_stopped_channel_tells_admins_who_read_the_project() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_channel_stopped", |pool| async move {
        let world = world(&pool).await?;
        let org = world.owner.org_id;
        // An org admin with no read access to the project.
        let steward = outsider(&pool, &world.owner).await?;
        let role = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Org only',ARRAY['manage_org'])")
            .bind(role).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
            .bind(Uuid::new_v4()).bind(org).bind(steward.actor_id).bind(role).execute(&pool).await?;
        link(&pool, world.app, "USTEWARD", &steward).await?;
        // Only people who added an application are chosen, and nobody is left who did.
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,notify_admins,notify_adders) VALUES($1,false,true)")
            .bind(world.owner.project_id).execute(&pool).await?;
        sqlx::query("UPDATE telemetry_applications SET created_by=NULL").execute(&pool).await?;
        world.stub.removed.store(true, SeqCst);
        world.opens("production").await?;
        world.work().await?;
        assert!(world.stub.shown("DOWNER").contains("can no longer post incidents"));
        assert_eq!(world.stub.shown("DSTEWARD"), "");
        assert!(channel(&pool, world.owner.project_id).await?.live().is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_restart_after_posting_does_not_post_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_restart", |pool| async move {
        let world = world(&pool).await?;
        world.opens("production").await?;
        world.work().await?;
        // Slack took the post, but the server stopped before it saved the timestamp.
        sqlx::query("UPDATE chat_channel_posts SET state='open',message_ts=NULL,attempts=1")
            .execute(&pool)
            .await?;
        world.work().await?;
        assert_eq!(world.stub.sent("chat.postMessage", "C1").len(), 1);
        let (state, ts): (String, Option<String>) =
            sqlx::query_as("SELECT state,message_ts FROM chat_channel_posts")
                .fetch_one(&pool)
                .await?;
        assert_eq!((state.as_str(), ts.is_some()), ("posted", true));
        Ok(())
    })
    .await
}

#[test]
fn names_that_slack_would_link_stay_plain_text() {
    for name in [
        "@here",
        "#general",
        "evil.example/login",
        "/a_b_c",
        "a`b",
        "<!channel>",
        "*x*",
    ] {
        let incident = json!({"service": name, "kind": "service.http_5xx", "evidence": {"product": {"route": name}}});
        let what = what_failed(false, &incident);
        let shown = name.replace('`', "ˋ");
        assert_eq!(
            what,
            format!("HTTP 5xx on `{shown}` in `{shown}` (production)")
        );
        let facts = Facts {
            incident: Uuid::nil(),
            project_name: "Shop".into(),
            what: what.clone(),
            opened_at: None,
        };
        let dm = dm_detail("https://h", Uuid::nil(), &facts, &["a".into()])["card"].clone();
        let latest = json!({"what": what, "projectName": "Shop"});
        let (post, ..) = channel::card("https://h", Uuid::nil(), Uuid::nil(), &latest, 2, false);
        for card in [dm, post] {
            let blocks =
                crate::chat::slack::prompt_card_blocks(&card, Uuid::nil(), &[], "https://h");
            let section = blocks
                .iter()
                .find(|b| b["type"] == "section")
                .expect("a section");
            assert_eq!(section["text"]["verbatim"], true, "{section}");
            let text = section["text"]["text"].as_str().unwrap();
            // Outside the code spans nothing of the name is left.
            let outside: String = text.split('`').step_by(2).collect();
            assert!(
                !outside.contains(&shown) && text.matches('`').count() == 4,
                "{text}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_waiting_post_follows_the_channel_setting() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_channel_changed", |pool| async move {
        let world = world(&pool).await?;
        let choose = |channel: Option<&'static str>| {
            sqlx::query("UPDATE chat_project_channels SET channel_id=$1")
                .bind(channel)
                .execute(&pool)
        };
        let links = |channel: &str, incident: Uuid| {
            let link = format!("/incidents/{incident}");
            world.stub.shown(channel).contains(&link)
        };
        // Waiting for C1 through an outage while the channel changes to C2, back, and to C2.
        world.stub.outage.store(true, SeqCst);
        let first = world.opens("production").await?;
        world.work().await?;
        for channel in ["C2", "C1", "C2"] {
            choose(Some(channel)).await?;
            world.wait().await?;
            world.work().await?;
        }
        world.stub.outage.store(false, SeqCst);
        world.wait().await?;
        world.work().await?;
        assert!(links("C2", first), "{}", world.stub.shown("C2"));

        // Posted in C2; the second incident is not shown there yet when the channel changes.
        let second = world.opens("production").await?;
        choose(Some("C3")).await?;
        world.work().await?;
        assert!(world.stub.sent("chat.update", "C2").is_empty());
        assert!(links("C3", second), "{}", world.stub.shown("C3"));

        // Turned off while an edit waits.
        world.opens("production").await?;
        choose(None).await?;
        world.work().await?;
        assert!(world.stub.sent("chat.update", "C3").is_empty());
        assert_eq!(world.stub.shown("C1"), "", "the old channel got nothing");
        for channel in ["C2", "C3"] {
            let posts = world.stub.sent("chat.postMessage", channel).len();
            assert_eq!(posts, 1, "{channel}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_edit_slack_refuses_is_posted_again() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_edit_refused", |pool| async move {
        let world = world(&pool).await?;
        let everyone = ["DOWNER", "DEDITOR", "C1"];
        world.opens("production").await?;
        world.work().await?;
        world.stub.gone.store(true, SeqCst);
        world.opens("production").await?;
        world.work().await?;
        assert_eq!(world.stub.missing(2, &everyone), [""; 0]);
        // The new message is the one edited from now on.
        world.stub.gone.store(false, SeqCst);
        world.opens("production").await?;
        world.work().await?;
        assert_eq!(world.stub.missing(3, &everyone), [""; 0]);
        for conversation in everyone {
            let posts = world.stub.sent("chat.postMessage", conversation).len();
            assert_eq!(posts, 2, "{conversation}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_restart_during_an_edit_loses_no_incident() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_edit_restart", |pool| async move {
        let world = world(&pool).await?;
        sqlx::query("UPDATE chat_links SET dm_prompts=false WHERE external_user_id='UEDITOR'")
            .execute(&pool)
            .await?;
        world.opens("production").await?;
        world.work().await?;
        world.opens("production").await?;
        // Both edits are on their way when the server stops.
        world.stub.hold.store(true, SeqCst);
        let (dm, post) = (world.state.clone(), world.state.clone());
        let dm = tokio::spawn(async move { prompts::refresh_next(&dm).await });
        let post = tokio::spawn(async move { post_channel_next(&post).await });
        world.stub.arrived.acquire_many(2).await?.forget();
        dm.abort();
        post.abort();
        world.stub.hold.store(false, SeqCst);
        world.wait().await?;
        world.work().await?;
        assert_eq!(world.stub.missing(2, &["DOWNER", "C1"]), [""; 0]);
        Ok(())
    })
    .await
}
