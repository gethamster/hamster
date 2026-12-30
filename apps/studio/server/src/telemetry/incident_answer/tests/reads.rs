//! The reads against PostgreSQL and a local Slack and Signals.
use super::*;
use crate::{
    agent_access::Grant,
    chat::{alignment, incident_thread::host_entry},
    intelligence::sources,
    system_mcp::events::tests as events,
};
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, Uri},
};
use sqlx::PgPool;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
};

const TENANT: &str = "repository-tenant";
const BACKEND: &str = "repository-key";
const OTHER_BACKEND: &str = "other-key";

#[derive(Clone, Default)]
struct Stub {
    /// Signals' incidents of every project.
    incidents: Arc<Mutex<Vec<Value>>>,
    /// Who is in every Slack channel.
    members: Arc<Mutex<Vec<&'static str>>>,
    /// What `conversations.info` says of every Slack channel, over a private one of this workspace.
    channel: Arc<Mutex<Value>>,
    signals_down: Arc<AtomicBool>,
    /// Seconds before Signals answers one read.
    signals_slow: Arc<AtomicU64>,
    slack_down: Arc<AtomicBool>,
}

async fn reply(State(stub): State<Stub>, uri: Uri) -> (StatusCode, Json<Value>) {
    let ok = |body| (StatusCode::OK, Json(body));
    let missing = (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"})));
    if uri.path().starts_with("/v1/") {
        tokio::time::sleep(Duration::from_secs(stub.signals_slow.load(SeqCst))).await;
        if stub.signals_down.load(SeqCst) {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
        }
        let incidents = stub.incidents.lock().unwrap();
        return match uri.path() {
            // As Signals does: the project's newest 500, whatever their state.
            "/v1/incidents" => {
                let query = uri.query().unwrap_or_default();
                let own = |i: &&Value| {
                    query.contains(&format!("project_id={}", i["project_id"].as_str().unwrap()))
                };
                let items: Vec<_> = incidents.iter().filter(own).take(500).cloned().collect();
                ok(json!({"items": items}))
            }
            "/v1/telemetry/credentials" => ok(json!({"items": []})),
            path => match path.strip_prefix("/v1/incidents/") {
                Some(id) => match incidents.iter().find(|i| i["id"] == id) {
                    Some(incident) => ok(incident.clone()),
                    None => missing,
                },
                None => missing,
            },
        };
    }
    if stub.slack_down.load(SeqCst) {
        return ok(json!({"ok": false, "error": "internal_error"}));
    }
    ok(match uri.path() {
        "/conversations.info" => {
            let mut channel = json!({"id": "C1", "name": "ops", "is_channel": true,
                "is_private": true, "is_archived": false, "is_member": true, "is_shared": false,
                "is_ext_shared": false, "is_org_shared": false, "is_pending_ext_shared": false});
            for (field, value) in stub
                .channel
                .lock()
                .unwrap()
                .as_object()
                .into_iter()
                .flatten()
            {
                channel[field] = value.clone();
            }
            json!({"ok": true, "channel": channel})
        }
        "/conversations.members" => json!({"ok": true, "members": *stub.members.lock().unwrap(),
            "response_metadata": {"next_cursor": ""}}),
        "/users.info" => json!({"ok": true, "user": {"is_bot": false}}),
        _ => json!({"ok": true}),
    })
}

struct World {
    _identity: crate::identity_fixture::Fixture,
    state: AppState,
    stub: Stub,
    owner: Grant,
    editor: Grant,
    install: Uuid,
    /// Another project of the organization, which only the owner reads.
    other: Uuid,
}

async fn world(pool: &PgPool) -> anyhow::Result<World> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    let stub = Stub::default();
    *stub.members.lock().unwrap() = vec!["UBOT", "UOWNER", "UEDITOR"];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let app = Router::new().fallback(reply).with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    // SAFETY: database tests run one per process.
    unsafe {
        for name in [
            "STUDIO_SLACK_API_URL",
            "STUDIO_SIGNALS_URL",
            "STUDIO_HARNESS_URL",
        ] {
            std::env::set_var(name, &origin);
        }
        std::env::set_var(
            "STUDIO_SECRETS_KEYS",
            "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        );
    }
    crate::variables::sealed::register(pool);
    alignment::clear_health_cache();
    let state = events::state_for(pool.clone()).await?;
    let (owner, editor) = events::decider_and_editor(&state).await?;
    let (org, project) = (owner.org_id, owner.project_id);
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Payroll','payroll')")
        .bind(other)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(other).bind(org).bind(owner.actor_id).execute(pool).await?;
    for (id, backend) in [(project, BACKEND), (other, OTHER_BACKEND)] {
        sqlx::query("UPDATE projects SET backend_tenant_id=$2,backend_project_id=$3 WHERE id=$1")
            .bind(id)
            .bind(TENANT)
            .bind(backend)
            .execute(pool)
            .await?;
    }
    let entry = |repo: &str| json!({"organizationId": org, "tenantId": TENANT, "repo": repo, "signalsToken": "operator"});
    let credentials = json!({BACKEND: entry("/repositories/app.git"),
        OTHER_BACKEND: entry("/repositories/pay.git")});
    // SAFETY: as above.
    unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string()) };
    let install = Uuid::new_v4();
    let token = crate::variables::secret_store::store(install, Uuid::new_v4(), "xoxb-test").await?;
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UBOT',$3,5)")
        .bind(install).bind(org).bind(token).execute(pool).await?;
    for (user, grant) in [("UOWNER", &owner), ("UEDITOR", &editor)] {
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
            .bind(Uuid::new_v4()).bind(install).bind(user).bind(grant.actor_id).bind(grant.id).execute(pool).await?;
    }
    // A member of the organization who may not read the project, so it is not open to all.
    let outsider = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outsider')")
        .bind(outsider)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(outsider)
        .execute(pool)
        .await?;
    Ok(World {
        _identity: identity,
        state,
        stub,
        owner,
        editor,
        install,
        other,
    })
}

impl World {
    fn opens(&self, backend: &str, environment: &str) -> Uuid {
        let id = Uuid::new_v4();
        let mut incident = incident(0, environment, "2026-12-24T14:02:00Z");
        incident["id"] = json!(id);
        incident["tenant_id"] = json!(TENANT);
        incident["project_id"] = json!(backend);
        self.stub.incidents.lock().unwrap().insert(0, incident);
        id
    }

    /// A conversation of `who` whose latest message came from this Slack thread, or from the web.
    async fn asks(
        &self,
        who: &Grant,
        slack: Option<(&str, &str)>,
        guess: bool,
    ) -> anyhow::Result<ExecutionContext> {
        let pool = &self.state.pool;
        let (id, operation) = (Uuid::new_v4(), Uuid::new_v4().to_string());
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
            .bind(id).bind(who.org_id).bind(who.project_id).bind(who.actor_id).execute(pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,'system-agent')")
            .bind(id).bind(who.org_id).bind(who.project_id).bind(who.actor_id).bind(&operation).execute(pool).await?;
        if let Some((channel, thread)) = slack {
            let chat = json!({"homeFallback": guess, "projectGuess": guess, "slackThread":
                {"install": self.install, "conversation": channel, "thread": thread}});
            sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'agent_message','hash',$5,'complete')")
                .bind(who.org_id).bind(id).bind(who.actor_id).bind(&operation).bind(json!({"chat": chat})).execute(pool).await?;
            if channel.starts_with('C') {
                self.shared(who, &operation).await?;
            }
        }
        Ok(ExecutionContext {
            organization_id: who.org_id,
            actor_id: who.actor_id,
            initiating_actor_id: who.actor_id,
            conversation_id: Some(id),
            audience: vec![who.actor_id],
            project_id: Some(who.project_id),
            resource_id: Some(who.project_id),
            policy_revision: 1,
            external_grant_id: None,
            capabilities: vec![],
        })
    }

    /// Lets `member` open the conversation too.
    async fn adds(&self, conversation: Option<Uuid>, member: &Grant) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO agent_conversation_readers(conversation_id,member_id,org_id,added_by) VALUES($1,$2,$3,$4)")
            .bind(conversation).bind(member.actor_id).bind(self.owner.org_id).bind(self.owner.actor_id)
            .execute(&self.state.pool).await?;
        Ok(())
    }

    /// Whether `who` can open the conversation after its answers used what they used.
    async fn opens_for(&self, who: &Grant, conversation: Option<Uuid>) -> anyhow::Result<bool> {
        match sources::revalidate_conversation(&self.state, who.actor_id, conversation.unwrap())
            .await
        {
            Ok(()) => Ok(true),
            Err(AppError::Forbidden) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Every active member of the organization can read the project from now on.
    async fn open_to_all(&self) -> anyhow::Result<()> {
        sqlx::query("UPDATE memberships SET active=false WHERE user_id IN (SELECT id FROM users WHERE name='Outsider')")
            .execute(&self.state.pool).await?;
        Ok(())
    }

    async fn shared(&self, who: &Grant, operation: &str) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) VALUES($1,$2,$3,ARRAY[$2],false,false)")
            .bind(who.org_id).bind(who.actor_id).bind(operation).execute(&self.state.pool).await?;
        Ok(())
    }

    /// Hamster's message at `ts` in C1 about `incident`.
    async fn posted(&self, ts: &str, incident: Uuid) -> anyhow::Result<()> {
        self.row(incident, Some(ts), "posted", json!({})).await
    }

    /// `incident` joined the message about `leader`.
    async fn joined(&self, leader: Uuid, incident: Uuid) -> anyhow::Result<()> {
        self.row(
            incident,
            None,
            "joined",
            json!({"leader": leader.to_string()}),
        )
        .await
    }

    async fn row(
        &self,
        incident: Uuid,
        ts: Option<&str>,
        state: &str,
        detail: Value,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO chat_channel_posts(install_id,channel_id,kind,target_id,project_id,message_ts,state,detail) VALUES($1,'C1','incident',$2,$3,$4,$5,$6)")
            .bind(self.install).bind(incident).bind(self.owner.project_id).bind(ts).bind(state).bind(detail)
            .execute(&self.state.pool).await?;
        Ok(())
    }

    async fn says(
        &self,
        context: &ExecutionContext,
        capability: &str,
        args: Value,
    ) -> anyhow::Result<String> {
        let result = execute(&self.state, context, capability, args).await?;
        Ok(result["answer"].as_str().unwrap_or_default().to_owned())
    }

    async fn broken(&self, context: &ExecutionContext) -> anyhow::Result<String> {
        self.says(context, "incidents.list", json!({})).await
    }

    async fn here(&self, context: &ExecutionContext) -> anyhow::Result<String> {
        self.says(context, "incidents.get", json!({})).await
    }

    async fn about(&self, context: &ExecutionContext, id: &str) -> anyhow::Result<String> {
        self.says(context, "incidents.get", json!({"incident": id}))
            .await
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_open_incidents_or_why_they_are_not_known() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_answer_list", |pool| async move {
        let world = world(&pool).await?;
        let web = world.asks(&world.editor, None, false).await?;
        assert_eq!(world.broken(&web).await?, "No open incidents in Decisions.");

        world.opens(BACKEND, "staging");
        let first = world.opens(BACKEND, "production");
        world.opens(OTHER_BACKEND, "production");
        let result = execute(&world.state, &web, "incidents.list", json!({})).await?;
        let said = result["answer"].as_str().unwrap();
        assert!(
            said.starts_with("2 open incidents in Decisions:\n\n"),
            "{said}"
        );
        assert_eq!(
            result["incidents"][0]["incidentId"],
            json!(first),
            "production first"
        );
        assert_eq!(
            result["incidents"][0]["title"],
            "`TypeError` in `checkout-api` (production)"
        );

        // A project that was only a guess says how to correct it.
        let guessed = world.asks(&world.editor, Some(("D1", "9.9")), true).await?;
        assert!(world.broken(&guessed).await?.ends_with(WRONG_PROJECT));

        // A project the person cannot read, by its own ID.
        let other = json!({"projectId": world.other});
        assert_eq!(
            world.says(&web, "incidents.list", other.clone()).await?,
            NO_ACCESS
        );
        let owner = world.asks(&world.owner, None, false).await?;
        let said = world.says(&owner, "incidents.list", other).await?;
        assert!(said.starts_with("1 open incident in Payroll:"), "{said}");

        // The owner lets a teammate open the conversation, who reads only its own project.
        world.adds(owner.conversation_id, &world.editor).await?;
        let other = json!({"projectId": world.other});
        assert_eq!(
            world.says(&owner, "incidents.list", other).await?,
            NOT_WITH_OTHERS
        );
        let said = world.broken(&owner).await?;
        assert!(said.starts_with("2 open incidents in Decisions:"), "{said}");

        // 500 newer closed incidents hide the two open ones.
        for _ in 0..500 {
            world.opens(BACKEND, "production");
            world.stub.incidents.lock().unwrap()[0]["status"] = json!("closed");
        }
        let said = world.broken(&web).await?;
        assert!(
            !said.contains("No open incidents") && said.contains("older ones may be missing"),
            "{said}"
        );
        // The records Studio drops from the page count too.
        world.stub.incidents.lock().unwrap()[0]["scope"] = json!("system");
        let said = world.broken(&web).await?;
        assert!(!said.contains("No open incidents"), "{said}");

        world.stub.signals_down.store(true, SeqCst);
        let said = world.broken(&web).await?;
        assert!(
            said.starts_with(
                "I cannot reach Signals now, so I do not know what is broken in Decisions."
            ),
            "{said}"
        );
        // SAFETY: as in world.
        unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}") };
        let said = world.broken(&web).await?;
        assert!(
            said.starts_with("Signals is not set up for this project"),
            "{said}"
        );
        // SAFETY: as in world.
        unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "not JSON") };
        let failed = world.broken(&web).await;
        assert!(failed.is_err(), "another failure is not that: {failed:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_here_is_the_incident_of_the_message_above() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_answer_here", |pool| async move {
        let world = world(&pool).await?;
        let ids: Vec<Uuid> = (0..4).map(|_| world.opens(BACKEND, "production")).collect();
        world.posted("1.1", ids[0]).await?;
        world.posted("2.2", ids[1]).await?;
        world.joined(ids[1], ids[2]).await?;
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,conversation_id,message_ts,kind,target_id,detail) VALUES($1,$2,'UEDITOR','D1','3.3','notice',$3,$4)")
            .bind(Uuid::new_v4()).bind(world.install).bind(world.owner.project_id)
            .bind(json!({"incidents": [ids[3].to_string()]})).execute(&pool).await?;

        // A channel post.
        let post = world.asks(&world.editor, Some(("C1", "1.1")), false).await?;
        let said = world.here(&post).await?;
        assert!(
            said.starts_with("`TypeError` in `checkout-api` (production). Open since"),
            "{said}"
        );
        assert!(said.contains(&ids[0].to_string()), "{said}");
        // A post another incident joined.
        let several = world.asks(&world.editor, Some(("C1", "2.2")), false).await?;
        let said = world.here(&several).await?;
        assert!(said.starts_with("This message is about 2 incidents:"), "{said}");
        assert!(said.ends_with("Which one do you mean?"), "{said}");
        let said = world.about(&several, &ids[2].to_string()).await?;
        assert!(said.contains(&ids[2].to_string()) && !said.contains("Which one"), "{said}");
        // A link the person typed wins over the message, also over one about a single incident.
        let typed = links::incident(world.state.config.origin(), world.owner.project_id, &ids[2].to_string());
        for context in [&several, &post] {
            let said = world.about(context, &typed).await?;
            assert!(said.contains(&ids[2].to_string()) && !said.contains("Which one"), "{said}");
        }
        // A direct message.
        let dm = world.asks(&world.editor, Some(("D1", "3.3")), false).await?;
        assert!(world.here(&dm).await?.contains(&ids[3].to_string()));
        // Another thread, another conversation with the same timestamp, and the web app.
        for place in [Some(("C1", "4.4")), Some(("D1", "1.1")), None] {
            let context = world.asks(&world.editor, place, false).await?;
            assert_eq!(world.here(&context).await?, WHICH, "{place:?}");
        }

        // A channel conversation from before the thread was stored with each message.
        let old = world.asks(&world.editor, None, false).await?;
        let operation: String =
            sqlx::query_scalar("SELECT creation_operation FROM agent_conversations WHERE id=$1")
                .bind(old.conversation_id).fetch_one(&pool).await?;
        world.shared(&world.editor, &operation).await?;
        assert_eq!(world.broken(&old).await?, UNCHECKED, "a channel nobody can name");
        sqlx::query("INSERT INTO chat_ask_origins(agent_conversation_id,install_id,conversation_id,thread_id) VALUES($1,$2,'C1','1.1')")
            .bind(old.conversation_id).bind(world.install).execute(&pool).await?;
        assert!(world.here(&old).await?.contains(&ids[0].to_string()));

        // An incident of another project: not by its ID, and by its link only for its readers.
        let foreign = world.opens(OTHER_BACKEND, "production").to_string();
        let origin = world.state.config.origin();
        let web = world.asks(&world.editor, None, false).await?;
        assert_eq!(world.about(&web, &foreign).await?, WHICH);
        let link = links::incident(origin, world.other, &foreign);
        assert_eq!(world.about(&web, &link).await?, NO_ACCESS);
        let owner = world.asks(&world.owner, None, false).await?;
        assert!(world.about(&owner, &link).await?.contains(&foreign));
        // Nor under a link that names this project.
        let link = links::incident(origin, world.owner.project_id, &foreign);
        assert_eq!(world.about(&owner, &link).await?, WHICH);

        // The agent is told the same words after another incident joins the message.
        let chat = json!({"slackThread":
            {"install": world.install, "conversation": "C1", "thread": "1.1"}});
        let before = host_entry(&world.state, &mut *world.state.pool.acquire().await?, Some(&chat)).await?.expect("an entry");
        assert!(before.contains(&links::signals_incidents(origin, world.owner.project_id)), "{before}");
        // No single incident: the agent would send it in place of "here" or of a typed link.
        assert!(ids.iter().all(|id| !before.contains(&id.to_string())), "{before}");
        world.joined(ids[0], ids[3]).await?;
        assert!(world.here(&post).await?.starts_with("This message is about 2 incidents:"));
        assert_eq!(host_entry(&world.state, &mut *world.state.pool.acquire().await?, Some(&chat)).await?, Some(before));
        assert_eq!(host_entry(&world.state, &mut *world.state.pool.acquire().await?, Some(&json!({"place": "direct"}))).await?, None);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_channel_hears_of_incidents_only_when_all_may_read_them() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_answer_channel", |pool| async move {
        let world = world(&pool).await?;
        let id = world.opens(BACKEND, "production");
        world.posted("1.1", id).await?;
        let channel = world.asks(&world.editor, Some(("C1", "1.1")), false).await?;
        assert!(world.broken(&channel).await?.starts_with("1 open incident"));

        // The work on it and the saved analysis.
        let thread = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
            .bind(thread).bind(world.owner.org_id).bind(world.owner.project_id).bind(world.owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'T','B','delivery')")
            .bind(thread).execute(&pool).await?;
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,incident_id,title,summary,reference,state,thread_id,analysis_outcome) VALUES($1,$2,$3,'k','incident',$4,'T','The cart is empty.','{}','started',$5,'suggested')")
            .bind(Uuid::new_v4()).bind(world.owner.org_id).bind(world.owner.project_id).bind(id).bind(thread).execute(&pool).await?;
        let said = world.here(&channel).await?;
        assert!(said.contains(&format!("/threads/{thread}")), "{said}");
        assert!(said.contains("Analysis by Hamster: The cart is empty."), "{said}");

        let refused = |said: String, expected: &str| {
            assert_eq!(said, expected);
            assert!(!said.contains("Decisions"), "names no project");
        };
        // Another channel, with a person who is not linked to Hamster: who is in a channel is
        // remembered for a short time, so each case has its own.
        world.stub.members.lock().unwrap().push("USTRANGER");
        sqlx::query("INSERT INTO chat_channel_posts(install_id,channel_id,kind,target_id,project_id,message_ts,state) VALUES($1,'C2','incident',$2,$3,'1.1','posted')")
            .bind(world.install)
            .bind(id)
            .bind(world.owner.project_id)
            .execute(&pool)
            .await?;
        let mixed = world.asks(&world.editor, Some(("C2", "1.1")), false).await?;
        refused(world.broken(&mixed).await?, NOT_HERE);
        refused(world.here(&mixed).await?, NOT_HERE);
        // The same person asks in a direct message.
        let dm = world.asks(&world.editor, Some(("D1", "7.7")), false).await?;
        assert!(world.broken(&dm).await?.starts_with("1 open incident"));

        // A linked member of the audience who cannot read the project.
        let outsider: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name='Outsider'")
            .fetch_one(&pool).await?;
        let mut mixed = channel.clone();
        mixed.audience.push(outsider);
        refused(world.broken(&mixed).await?, NOT_HERE);
        // The asker cannot read it.
        let mut asker = world.asks(&world.editor, None, false).await?;
        (asker.actor_id, asker.audience) = (outsider, vec![outsider]);
        refused(world.broken(&asker).await?, NO_ACCESS);

        // Slack cannot say who is in the channel.
        world.stub.slack_down.store(true, SeqCst);
        let unknown = world.asks(&world.editor, Some(("C3", "1.1")), false).await?;
        refused(world.broken(&unknown).await?, UNCHECKED);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_answer_closes_the_conversation_to_who_cannot_read_its_project()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_answer_readers", |pool| async move {
        let world = world(&pool).await?;
        *world.stub.members.lock().unwrap() = vec!["UBOT", "UOWNER"];
        let foreign = world.opens(OTHER_BACKEND, "production");
        world.opens(BACKEND, "production");
        let payroll = json!({"projectId": world.other});
        let link = json!({"incident": links::incident(world.state.config.origin(), world.other, &foreign.to_string())});
        // The web app, a Slack channel and a direct message; the teammate is added after or before.
        for (n, (place, before, capability, args)) in [
            (None, false, "incidents.list", &payroll),
            (None, false, "incidents.get", &link),
            (Some(("C7", "1.1")), false, "incidents.list", &payroll),
            (Some(("C7", "1.2")), true, "incidents.list", &payroll),
            (Some(("D7", "1.3")), false, "incidents.get", &link),
        ]
        .into_iter()
        .enumerate()
        {
            let mut asked = world.asks(&world.owner, place, false).await?;
            let mut state = world.state.clone();
            if place.is_some() {
                // As a message from Slack runs: under the person's grant for the home project.
                asked.external_grant_id = Some(world.owner.id);
                let (org, home) = (world.owner.org_id, world.owner.project_id);
                state.authz = Arc::new(state.authz.within_project(org, home, world.owner.id));
                sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) SELECT $1,$2,$3,id,$4,'e' FROM chat_links WHERE external_user_id='UOWNER'")
                    .bind(world.install).bind(place.unwrap().0).bind(place.unwrap().1).bind(asked.conversation_id).execute(&pool).await?;
            }
            if before {
                world.adds(asked.conversation_id, &world.editor).await?;
            }
            let result = execute(&state, &asked, capability, args.clone()).await?;
            assert!(result["answer"].as_str().unwrap().contains(&foreign.to_string()), "{n}: {result}");
            sources::capture(&state, &asked, &result).await?;
            if !before {
                world.adds(asked.conversation_id, &world.editor).await?;
            }
            assert!(!world.opens_for(&world.editor, asked.conversation_id).await?, "{n}");
            assert!(world.opens_for(&world.owner, asked.conversation_id).await?, "{n}: the asker");
        }
        // An answer about a project the teammate reads keeps the conversation open to them.
        let asked = world.asks(&world.owner, None, false).await?;
        let result = execute(&world.state, &asked, "incidents.list", json!({})).await?;
        sources::capture(&world.state, &asked, &result).await?;
        assert!(world.opens_for(&world.editor, asked.conversation_id).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_public_channel_hears_of_a_project_every_member_reads() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_answer_public", |pool| async move {
        let world = world(&pool).await?;
        world.opens(BACKEND, "production");
        let is = |fields: Value| *world.stub.channel.lock().unwrap() = fields;
        let ask = async |channel: &str| -> anyhow::Result<String> {
            let context = world
                .asks(&world.editor, Some((channel, "1.1")), false)
                .await?;
            world.broken(&context).await
        };
        // Private, then made public: who is there no longer counts.
        assert!(ask("C1").await?.starts_with("1 open incident"));
        is(json!({"is_private": false}));
        assert_eq!(ask("C1").await?, RESTRICTED);
        assert_eq!(ask("C2").await?, RESTRICTED);
        // The project is outside what the channel's people may read together.
        let outsider: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name='Outsider'")
            .fetch_one(&pool)
            .await?;
        let mut mixed = world
            .asks(&world.editor, Some(("C2", "1.1")), false)
            .await?;
        mixed.audience.push(outsider);
        assert_eq!(world.broken(&mixed).await?, RESTRICTED);

        world.open_to_all().await?;
        assert!(ask("C2").await?.starts_with("1 open incident"));

        // A guest of the organization can never read a project. The public channel does not count
        // them, also for a project that is not the conversation's own.
        let guest = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Guest')")
            .bind(guest)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'guest')")
            .bind(world.owner.org_id)
            .bind(guest)
            .execute(&pool)
            .await?;
        assert!(ask("C2").await?.starts_with("1 open incident"));
        world.opens(OTHER_BACKEND, "production");
        let payroll = json!({"projectId": world.other});
        let mut away = world.asks(&world.owner, Some(("C2", "1.1")), false).await?;
        sqlx::query("UPDATE chat_ask_audiences SET fallback=true")
            .execute(&pool)
            .await?;
        // The editor, a full member, cannot read Payroll.
        assert_eq!(
            world.says(&away, "incidents.list", payroll.clone()).await?,
            RESTRICTED
        );
        sqlx::query("UPDATE memberships SET active=false WHERE user_id=$1")
            .bind(world.editor.actor_id)
            .execute(&pool)
            .await?;
        let said = world.says(&away, "incidents.list", payroll).await?;
        assert!(said.starts_with("1 open incident in Payroll"), "{said}");
        sqlx::query("UPDATE memberships SET active=true WHERE user_id=$1")
            .bind(world.editor.actor_id)
            .execute(&pool)
            .await?;
        (away.actor_id, away.audience) = (guest, vec![guest]);
        assert_eq!(world.broken(&away).await?, NO_ACCESS, "a guest asks");
        // Cards, alerts and link previews still count the guest, and so does a private channel.
        let (org, project) = (world.owner.org_id, world.owner.project_id);
        assert!(
            !audience::resource_permission_for_all_active_members(
                &world.state,
                org,
                project,
                "read"
            )
            .await?
        );
        is(json!({}));
        world.stub.members.lock().unwrap().push("USTRANGER");
        let install = crate::chat::install(&world.state, world.install)
            .await?
            .unwrap();
        let card = check_post_audience(&world.state, &install, org, project, "C6").await?;
        assert!(matches!(card, AudienceVerdict::Refused(_)), "{card:?}");
        assert_eq!(ask("C6").await?, NOT_HERE);
        world.stub.members.lock().unwrap().pop();
        sqlx::query("DELETE FROM memberships WHERE user_id=$1")
            .bind(guest)
            .execute(&pool)
            .await?;

        for other in [
            "is_shared",
            "is_ext_shared",
            "is_org_shared",
            "is_pending_ext_shared",
            "is_archived",
        ] {
            is(json!({"is_private": false, other: true}));
            assert_eq!(ask("C2").await?, NOT_THIS_CHANNEL, "{other}");
        }
        is(json!({"is_ext_shared": true}));
        assert_eq!(
            ask("C3").await?,
            NOT_THIS_CHANNEL,
            "a private channel shared with a company"
        );
        // As the incident card: in a private channel, a person who is not linked to Hamster sees
        // what every member of the organization can read.
        is(json!({}));
        world.stub.members.lock().unwrap().push("USTRANGER");
        assert!(ask("C4").await?.starts_with("1 open incident"));
        world.stub.slack_down.store(true, SeqCst);
        assert_eq!(ask("C5").await?, UNCHECKED);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_slow_signals_does_not_hold_the_answer() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_answer_slow", |pool| async move {
        let world = world(&pool).await?;
        let ids: Vec<Uuid> = (0..4).map(|_| world.opens(BACKEND, "production")).collect();
        world.posted("1.1", ids[0]).await?;
        for id in &ids[1..] {
            world.joined(ids[0], *id).await?;
        }
        let asked = world
            .asks(&world.editor, Some(("C1", "1.1")), false)
            .await?;
        // No single read is over the limit, all of them together are.
        world.stub.signals_slow.store(7, SeqCst);
        let started = std::time::Instant::now();
        let said = world.here(&asked).await?;
        assert!(said.starts_with("I cannot reach Signals now"), "{said}");
        assert!(
            started.elapsed() < ANSWER_WITHIN + Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        Ok(())
    })
    .await
}
