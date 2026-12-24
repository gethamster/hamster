//! Thread previews: the current generation's agent declares ports, members who can
//! run the thread open them, their use holds suspension, and a wake restores them.
use super::*;
use crate::team_work::preview::{list, record, resolve};

pub(super) const START: &str = "cd /sandbox/app && npm run dev";

/// The contract thread at its first, active generation.
#[derive(Clone, Copy)]
pub(super) struct Thread {
    pub org: Uuid,
    pub actor: Uuid,
    pub project: Uuid,
    pub thread: Uuid,
    pub conversation: Uuid,
    pub grant: Uuid,
    pub binding: Uuid,
}

fn declare(port: i64, operation: &str) -> Value {
    json!({"operationId":operation,"port":port,"name":"web","start":START})
}

async fn authorize(
    state: &AppState,
    t: &Thread,
    member: Uuid,
    port: Option<u16>,
) -> AppResult<Value> {
    let mut input = json!({"tenant_id":"contract","actor_id":member,"organization_id":t.org,
        "conversation_id":t.conversation,"operation_id":Uuid::new_v4(),"backend_project":null,
        "action":"execute","sandbox_ref":"tm-contract","external_grant_id":null});
    if let Some(port) = port {
        input["port"] = json!(port);
    }
    crate::integrations::sandbox_access::authorize_member(state, "contract", input).await
}

/// A member's preview forward while a dispatch syncs its owner's role: the forward holds
/// the organization row `FOR SHARE` and waits for the environment row the dispatch holds,
/// and the dispatch's role sync waits for the organization row `FOR UPDATE` on its own
/// connection (`tenant_roles::recheck_with`). The forward is refused as busy within the
/// bound, keeping nothing; the sync then gets the row and the dispatch completes.
async fn forward_meets_a_syncing_dispatch(
    state: &AppState,
    pool: &PgPool,
    t: &Thread,
    runner: Uuid,
) -> anyhow::Result<()> {
    const BOUND: std::time::Duration = std::time::Duration::from_secs(7);
    let used = || {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT last_preview_at FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(t.thread)
        .fetch_one(pool)
    };
    let before = used().await?;
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE")
        .bind(t.thread)
        .execute(&mut *dispatch)
        .await?;
    let forward = tokio::spawn({
        let (state, t) = (state.clone(), *t);
        async move { authorize(&state, &t, runner, Some(3000)).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let sync = tokio::spawn({
        let (pool, org) = (pool.clone(), t.org);
        async move {
            let mut sync = pool.begin().await?;
            sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
                .bind(org)
                .execute(&mut *sync)
                .await?;
            sync.commit().await?;
            anyhow::Ok(())
        }
    });
    let answer = tokio::time::timeout(BOUND, forward).await;
    assert!(
        matches!(&answer, Ok(Ok(Err(AppError::Unavailable(message)))) if message == crate::team_work::THREAD_BUSY),
        "the forward is refused as busy within {BOUND:?}: {answer:?}"
    );
    tokio::time::timeout(BOUND, sync).await???;
    dispatch.commit().await?;
    assert_eq!(used().await?, before, "a refused forward records no use");
    Ok(())
}

/// `team.preview`'s record in its own committed transaction. The execute check and thread
/// lock around it in the shared operation path are covered through `call` below.
async fn open(
    state: &AppState,
    binding: &crate::team_work::minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let preview = record(&mut tx, binding, args).await?;
    tx.commit().await?;
    Ok(preview)
}

/// Each listed preview as `(generation, port, active, canOpen)`, oldest first.
async fn cards(
    state: &AppState,
    t: &Thread,
    member: Uuid,
) -> anyhow::Result<Vec<(i64, i64, bool, bool)>> {
    Ok(list(state, member, t.org, t.thread)
        .await?
        .iter()
        .map(|p| {
            (
                p["generation"].as_i64().unwrap_or(0),
                p["port"].as_i64().unwrap_or(0),
                p["active"] == true,
                p["canOpen"] == true,
            )
        })
        .collect())
}

/// Declares, lists, authorizes, resolves and holds; returns the member who can run
/// the thread without having started it.
pub(super) async fn declared(state: &AppState, pool: &PgPool, t: &Thread) -> anyhow::Result<Uuid> {
    let (gen1, _) = active(state, t.binding).await?;
    let opened = open(state, &gen1, &declare(3000, "p-1"))
        .await
        .map_err(|error| anyhow::anyhow!("the agent declares a preview: {error:?}"))?;
    assert_eq!(
        (
            &opened["preview"]["active"],
            &opened["preview"]["start"],
            &opened["preview"]["sandboxId"]
        ),
        (&json!(true), &json!(START), &json!("tm-contract"))
    );
    assert_eq!(
        open(state, &gen1, &declare(3000, "p-1")).await?["preview"]["at"],
        opened["preview"]["at"],
        "an operation replays its declaration"
    );
    assert!(matches!(
        open(
            state,
            &gen1,
            &json!({"operationId":"p-1","port":3000,"name":"api","start":START})
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        open(state, &gen1, &declare(3000, "p-2")).await?["preview"]["operationId"],
        "p-1",
        "one preview per generation and port"
    );
    for invalid in [
        declare(80, "p-3"),
        declare(18785, "p-3"),
        json!({"operationId":"p-3","port":3005,"name":"web","start":"npm run dev\nrm -rf /"}),
        json!({"operationId":"p-3","port":3005,"name":"Web","start":START}),
        json!({"operationId":"p-3","port":3005,"name":"web"}),
        json!({"operationId":"p-3","port":3005,"name":"web","start":null}),
    ] {
        assert!(matches!(
            open(state, &gen1, &invalid).await,
            Err(AppError::Invalid(_))
        ));
    }
    open(
        state,
        &gen1,
        &json!({"operationId":"p-4","port":3001,"name":"api","start":START}),
    )
    .await?;
    for port in 3002..=3003 {
        open(state, &gen1, &declare(port, &format!("p-{port}"))).await?;
    }
    assert!(matches!(
        open(state, &gen1, &declare(3004, "p-5")).await,
        Err(AppError::Conflict(_))
    ));
    let ports: Vec<i64> =
        sqlx::query_scalar("SELECT preview_ports FROM team_delivery_bindings WHERE id=$1")
            .bind(t.binding)
            .fetch_one(pool)
            .await?;
    assert_eq!(ports, [3000, 3001, 3002, 3003]);

    // A second member who can run the project's threads, a project reader, a member
    // with a grant on this thread alone, a member of another project, someone
    // outside the organization, and the owner of another organization.
    let other_project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Elsewhere','elsewhere')")
        .bind(other_project)
        .bind(t.org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(other_project).bind(t.org).bind(t.actor).execute(pool).await?;
    crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, t.org).await?;
    let [runner, reader, thread_only, elsewhere, outsider, foreign] =
        std::array::from_fn(|_| Uuid::new_v4());
    for (user, grant) in [
        (runner, Some(("Executor", t.project))),
        (reader, Some(("Viewer", t.project))),
        (thread_only, Some(("Executor", t.thread))),
        (elsewhere, Some(("Executor", other_project))),
        (outsider, None),
        (foreign, None),
    ] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Preview member')")
            .bind(user)
            .execute(pool)
            .await?;
        if let Some((role, resource)) = grant {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(t.org)
                .bind(user)
                .execute(pool)
                .await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
                .bind(Uuid::new_v4()).bind(t.org).bind(resource).bind(user).bind(role).execute(pool).await?;
        }
    }
    // `bootstrap_org` joins the installation's one workspace, so build the other
    // organization by hand: its member runs everything in it.
    let foreign_org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Foreign','foreign')")
        .bind(foreign_org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(foreign_org)
        .bind(foreign)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(foreign_org)
        .bind(foreign)
        .execute(pool)
        .await?;
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Foreign runner',ARRAY['read','execute'])")
        .bind(role).bind(foreign_org).execute(pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
        .bind(Uuid::new_v4()).bind(foreign_org).bind(foreign).bind(role).execute(pool).await?;
    assert!(
        state
            .authz
            .check(foreign, foreign_org, foreign_org, "execute")
            .await
            .is_ok(),
        "the other organization's member runs it"
    );
    assert!(
        state
            .authz
            .check(thread_only, t.org, t.thread, "execute")
            .await
            .is_ok(),
        "a grant on the thread alone does run the thread"
    );
    let seen = list(state, runner, t.org, t.thread).await?;
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0]["canOpen"], true);
    assert!(
        seen[0].get("start").is_none(),
        "the start command stays the agent's"
    );
    let seen = Box::pin(status(state, reader, t.org, t.thread))
        .await
        .map_err(|error| anyhow::anyhow!("a reader reads the thread: {error:?}"))?;
    assert_eq!(
        (
            &seen["previews"][0]["active"],
            &seen["previews"][0]["canOpen"]
        ),
        (&json!(true), &json!(false)),
        "a reader sees the preview without a link"
    );
    assert_eq!(
        list(state, thread_only, t.org, t.thread).await?[0]["canOpen"],
        false,
        "the card offers only what sandbox access admits"
    );

    // A delivered thread's conversation carries its execution project, and sandbox
    // access names the sandbox by its provider UUID.
    sqlx::query("UPDATE agent_conversations SET execution_tenant='contract',execution_project='contract' WHERE id=$1")
        .bind(t.conversation)
        .execute(pool)
        .await?;
    let provider_id = |id: String| {
        sqlx::query("WITH b AS (UPDATE team_delivery_bindings SET sandbox_id=$2 WHERE id=$1) UPDATE team_delivery_environments SET sandbox_id=$2 WHERE thread_id=$3")
            .bind(t.binding).bind(id).bind(t.thread)
    };
    provider_id(Uuid::new_v4().to_string())
        .execute(pool)
        .await?;
    let admitted = authorize(state, t, runner, Some(3000))
        .await
        .map_err(|error| anyhow::anyhow!("a runner opens a declared port: {error:?}"))?;
    assert_eq!(
        (
            &admitted["resource_id"],
            &admitted["owner_binding"]["binding_id"]
        ),
        (&json!(t.thread), &json!(t.binding)),
        "a member who can run the thread, not only its starter"
    );
    let used: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT last_preview_at FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(t.thread)
    .fetch_one(pool)
    .await?;
    assert!(used.is_some(), "an authorization with a port records use");
    forward_meets_a_syncing_dispatch(state, pool, t, runner).await?;
    // Sandbox access asks with the method, its action and no port: the preview's
    // provenance `GetSandbox` is a read and its `ForwardTcp` an execute. Those are
    // the only methods a member who did not start the thread gets; every other one
    // stays with its starter's conversation, which `team.start` makes private and
    // owned by the starter (`conversations::ensure_isolated`).
    sqlx::query("UPDATE resources SET private=true WHERE id=$1")
        .bind(t.conversation)
        .execute(pool)
        .await?;
    let mut tx = pool.begin().await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, t.org, t.conversation, t.actor)
        .await?;
    tx.commit().await?;
    // Sandbox access names the port a `ForwardTcp` opens; these open the declared 3000.
    let forward = |member: Uuid, action: &str, method: Option<&str>, port: Option<u16>| {
        crate::integrations::sandbox_access::authorize_member(
            state,
            "contract",
            json!({"tenant_id":"contract","actor_id":member,"organization_id":t.org,
                "conversation_id":t.conversation,"operation_id":Uuid::new_v4(),"backend_project":null,
                "action":action,"sandbox_ref":"tm-contract","external_grant_id":null,"method":method,
                "forward_port":port}),
        )
    };
    let ask = |member: Uuid, action: &str, method: Option<&str>| {
        forward(
            member,
            action,
            method,
            (method == Some("ForwardTcp")).then_some(3000),
        )
    };
    let mut admitted = vec![
        (runner, "read", Some("GetSandbox")),
        (runner, "execute", Some("ForwardTcp")),
    ];
    // The starter is unchanged: every read and execute method, and an older sandbox
    // access that sends none.
    for (action, method) in [
        ("read", Some("GetSandbox")),
        ("read", Some("GetSandboxPolicyStatus")),
        ("execute", Some("ForwardTcp")),
        ("execute", Some("ExecSandbox")),
        ("execute", Some("CreateSshSession")),
        ("execute", Some("UpdateConfig")),
        ("execute", Some("StartSandbox")),
        ("execute", Some("StopSandbox")),
        ("read", None),
        ("execute", None),
    ] {
        admitted.push((t.actor, action, method));
    }
    for (member, action, method) in admitted {
        ask(member, action, method).await.map_err(|error| {
            anyhow::anyhow!("{member}'s {action} {method:?} is admitted: {error:?}")
        })?;
    }
    for (action, method) in [
        ("execute", Some("ExecSandbox")),
        ("execute", Some("ExecSandboxInteractive")),
        ("execute", Some("CreateSshSession")),
        ("execute", Some("UpdateConfig")),
        ("execute", Some("StartSandbox")),
        ("execute", Some("StopSandbox")),
        ("read", Some("GetSandboxPolicyStatus")),
        ("create", Some("CreateSandbox")),
        ("delete", Some("DeleteSandbox")),
        // An older sandbox access that sends no method fails closed.
        ("read", None),
        ("execute", None),
    ] {
        assert!(
            ask(runner, action, method).await.is_err(),
            "a runner who did not start the thread is refused {action} {method:?}"
        );
    }
    // A forward from a member who did not start the thread reaches only a declared
    // port: never the agent's own, another listener, or a target without a port.
    for port in [Some(18785), Some(4000), None] {
        assert!(
            forward(runner, "execute", Some("ForwardTcp"), port)
                .await
                .is_err(),
            "a runner who did not start the thread is refused a forward to {port:?}"
        );
    }
    // Every preview request reaches here through sandbox access, so a thread sandbox's
    // reads share the organization's revision lock: another shared holder never blocks
    // them, while revocation, which takes it exclusively, still waits for them.
    let mut held = pool.begin().await?;
    sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR SHARE")
        .bind(t.org)
        .execute(&mut *held)
        .await?;
    for (member, action, method) in [
        (runner, "execute", Some("ForwardTcp")),
        (runner, "read", Some("GetSandbox")),
        (t.actor, "execute", Some("ExecSandbox")),
    ] {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ask(member, action, method),
        )
        .await
        .map_err(|_| anyhow::anyhow!("{member}'s {method:?} waits on a shared lock"))?
        .map_err(|error| anyhow::anyhow!("{member}'s {method:?} is admitted: {error:?}"))?;
    }
    held.rollback().await?;
    // The starter's decisions are main's: a read stays a read where they no longer
    // run the project, and a member granted the starter's conversation still did not
    // start the thread.
    let no_run = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'No running',ARRAY['execute'])")
        .bind(no_run).bind(t.org).execute(pool).await?;
    let [denied, shared] = std::array::from_fn(|_| Uuid::new_v4());
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'deny')")
        .bind(denied).bind(t.org).bind(t.project).bind(t.actor).bind(no_run).execute(pool).await?;
    ask(t.actor, "read", Some("GetSandbox"))
        .await
        .map_err(|error| {
            anyhow::anyhow!("a starter who no longer runs the project reads: {error:?}")
        })?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Executor'")
        .bind(shared).bind(t.org).bind(t.conversation).bind(runner).execute(pool).await?;
    assert!(
        ask(runner, "execute", Some("ExecSandbox")).await.is_err(),
        "a runner granted the starter's conversation is refused ExecSandbox"
    );
    sqlx::query(
        "WITH g AS (DELETE FROM authz_grants WHERE id=ANY($1)) DELETE FROM authz_roles WHERE id=$2",
    )
    .bind([denied, shared])
    .bind(no_run)
    .execute(pool)
    .await?;
    authorize(state, t, runner, Some(3000))
        .await
        .map_err(|error| {
            anyhow::anyhow!("the preview runtime opens a declared port for a runner: {error:?}")
        })?;
    sqlx::query("UPDATE resources SET private=false WHERE id=$1")
        .bind(t.conversation)
        .execute(pool)
        .await?;
    authorize(state, t, t.actor, Some(3001))
        .await
        .map_err(|error| anyhow::anyhow!("the starter opens a declared port: {error:?}"))?;
    for (member, port, why) in [
        (runner, Some(18785), "the agent's own port"),
        (runner, Some(4000), "an undeclared port"),
        (reader, Some(3000), "a project reader"),
        (reader, None, "a project reader's connection"),
        (
            thread_only,
            Some(3000),
            "a grant on the thread without the project",
        ),
        (elsewhere, Some(3000), "a member of another project"),
        (outsider, Some(3000), "someone outside the organization"),
        (foreign, Some(3000), "another organization's owner"),
    ] {
        assert!(
            authorize(state, t, member, port).await.is_err(),
            "{why} is refused"
        );
    }
    // Reading the project and running the thread is not enough, whatever action is asked.
    let viewer = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
        .bind(viewer).bind(t.org).bind(t.project).bind(thread_only).execute(pool).await?;
    for port in [Some(3000), None] {
        let mut input = json!({"tenant_id":"contract","actor_id":thread_only,"organization_id":t.org,
            "conversation_id":t.conversation,"operation_id":Uuid::new_v4(),"backend_project":null,
            "action":"read","sandbox_ref":"tm-contract","external_grant_id":null});
        if let Some(port) = port {
            input["port"] = json!(port);
        }
        assert!(
            crate::integrations::sandbox_access::authorize_member(state, "contract", input)
                .await
                .is_err(),
            "a project reader who runs the thread is refused a read ({port:?})"
        );
    }
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(viewer)
        .execute(pool)
        .await?;
    // The organization, tenant, conversation and sandbox name must all be this thread's.
    let base = json!({"tenant_id":"contract","actor_id":runner,"organization_id":t.org,
        "conversation_id":t.conversation,"operation_id":Uuid::new_v4(),"backend_project":null,
        "action":"execute","sandbox_ref":"tm-contract","external_grant_id":null,"port":3000});
    for (field, value, tenant, why) in [
        (
            "organization_id",
            json!(foreign_org),
            "contract",
            "another organization",
        ),
        (
            "tenant_id",
            json!("elsewhere"),
            "contract",
            "another tenant in the request",
        ),
        (
            "tenant_id",
            json!("contract"),
            "elsewhere",
            "another access tenant",
        ),
        (
            "conversation_id",
            json!(Uuid::new_v4()),
            "contract",
            "another conversation",
        ),
        (
            "sandbox_ref",
            json!("tm-contract-2"),
            "contract",
            "another sandbox name",
        ),
    ] {
        let mut input = base.clone();
        input[field] = value;
        assert!(
            crate::integrations::sandbox_access::authorize_member(state, tenant, input)
                .await
                .is_err(),
            "{why} is refused"
        );
    }
    let mut foreign_input = base.clone();
    foreign_input["actor_id"] = json!(foreign);
    foreign_input["organization_id"] = json!(foreign_org);
    assert!(
        crate::integrations::sandbox_access::authorize_member(state, "contract", foreign_input)
            .await
            .is_err(),
        "another organization's owner naming their own organization is refused"
    );
    provider_id("sandbox-a".into()).execute(pool).await?;

    let resolved = resolve(state, runner, t.thread, 3000)
        .await
        .map_err(|error| anyhow::anyhow!("a runner resolves a preview: {error:?}"))?;
    assert_eq!(
        resolved,
        json!({"organization_id":t.org,"conversation_id":t.conversation,"sandbox_name":"tm-contract","ready":true})
    );
    for (member, port) in [
        (reader, 3000),
        (thread_only, 3000),
        (elsewhere, 3000),
        (outsider, 3000),
        (foreign, 3000),
        (runner, 4000),
    ] {
        assert!(matches!(
            resolve(state, member, t.thread, port).await,
            Err(AppError::NotFound)
        ));
    }
    // The later workspace sweep counts this organization's projects.
    sqlx::query("WITH g AS (DELETE FROM authz_grants WHERE resource_id=$1), r AS (DELETE FROM resources WHERE id=$1) DELETE FROM projects WHERE id=$1")
        .bind(other_project)
        .execute(pool)
        .await?;

    // The deferral: an ask while a preview was used a minute ago is recorded and waits;
    // 11 minutes since use, or a deferral past 60 minutes, promotes it, at once when
    // asked or on the idle pass.
    let request =
        json!({"operationId":"minion-suspend-1","generation":1,"draftCheckpoint":"a".repeat(64)});
    let used = |minutes: i32, held: i32| {
        sqlx::query("UPDATE team_delivery_environments SET last_preview_at=now()-make_interval(mins=>$2),preview_hold_started_at=CASE WHEN $3>0 THEN now()-make_interval(mins=>$3) END WHERE thread_id=$1")
            .bind(t.thread).bind(minutes).bind(held)
    };
    let asked = "SELECT e.phase,e.preview_hold_started_at IS NOT NULL,EXISTS(SELECT 1 FROM team_delivery_suspensions s WHERE s.thread_id=e.thread_id AND s.generation=e.generation) FROM team_delivery_environments e WHERE thread_id=$1";
    let mut tx = pool.begin().await?;
    used(1, 0).execute(&mut *tx).await?;
    request_suspension(&mut tx, &gen1, &request).await?;
    request_suspension(&mut tx, &gen1, &request).await?;
    let deferred: (String, bool, bool) = sqlx::query_as(asked)
        .bind(t.thread)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(
        deferred,
        ("active".into(), true, true),
        "an ask while the preview is in use is recorded and starts the deferral"
    );
    tx.rollback().await?;
    for (minutes, held) in [(11, 0), (1, 61)] {
        let mut tx = pool.begin().await?;
        used(minutes, held).execute(&mut *tx).await?;
        request_suspension(&mut tx, &gen1, &request).await?;
        let (phase, _, _): (String, bool, bool) = sqlx::query_as(asked)
            .bind(t.thread)
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(
            phase, "suspend_requested",
            "promoted after {minutes} min idle, {held} min deferred"
        );
        tx.rollback().await?;
    }
    // The idle pass promotes a deferred ask once the preview goes idle; Studio asks
    // nothing else of it while it waits.
    used(1, 0).execute(pool).await?;
    let mut tx = pool.begin().await?;
    request_suspension(&mut tx, &gen1, &request).await?;
    tx.commit().await?;
    crate::team_work::minion::idle_one(state).await?;
    let (phase, _, _): (String, bool, bool) =
        sqlx::query_as(asked).bind(t.thread).fetch_one(pool).await?;
    assert_eq!(phase, "active", "still in use: still deferred");
    // While deferred, the runtime has reported suspending, but the workspace reads as
    // held for the preview, not as pausing.
    let observed: Option<Value> =
        sqlx::query_scalar("SELECT workspace_observation FROM team_work WHERE thread_id=$1")
            .bind(t.thread)
            .fetch_one(pool)
            .await?;
    sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
        .bind(t.thread)
        .bind(json!({"phase":"suspending","generation":1}))
        .execute(pool)
        .await?;
    let workspace = &Box::pin(status(state, t.actor, t.org, t.thread)).await?["workspace"];
    assert_eq!(
        (&workspace["phase"], &workspace["previewHeld"]),
        (&json!("suspending"), &json!(true))
    );
    // A delivery withdraws the deferred ask and its deferral: its turn asks again, and
    // the next idle period is deferred afresh.
    let mut tx = pool.begin().await?;
    delivered(&mut tx, t.thread).await?;
    let withdrawn: (String, bool, bool) = sqlx::query_as(asked)
        .bind(t.thread)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(withdrawn, ("active".into(), false, false));
    tx.rollback().await?;
    used(11, 0).execute(pool).await?;
    assert!(crate::team_work::minion::idle_one(state).await?);
    let (phase, held, _): (String, bool, bool) =
        sqlx::query_as(asked).bind(t.thread).fetch_one(pool).await?;
    assert_eq!(
        (phase.as_str(), held),
        ("suspend_requested", false),
        "idle for 11 minutes: the pass promotes it"
    );
    assert_eq!(
        Box::pin(status(state, t.actor, t.org, t.thread)).await?["workspace"]["previewHeld"],
        false
    );
    // Undo the promotion: the contract test suspends this generation itself.
    sqlx::query("DELETE FROM team_delivery_suspensions WHERE thread_id=$1 AND generation=1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='active' WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    // A delivery that fails to send runs no turn, so the deferral it was admitted under
    // stands: its retries cannot keep restarting the 60 minutes.
    used(1, 30).execute(pool).await?;
    let (lifecycle, progress): (String, String) =
        sqlx::query_as("SELECT state,progress FROM team_work WHERE thread_id=$1")
            .bind(t.thread)
            .fetch_one(pool)
            .await?;
    let failing = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,next_attempt_at) VALUES($1,$2,'unsent',now()-interval '1 day')")
        .bind(failing).bind(t.thread).execute(pool).await?;
    let dispatched = crate::team_work::dispatch_one(state).await;
    let (attempts, failure, hold): (i32, Option<String>, Option<chrono::DateTime<chrono::Utc>>) = sqlx::query_as("SELECT d.attempts,d.failure_code,e.preview_hold_started_at FROM team_deliveries d JOIN team_delivery_environments e USING(thread_id) WHERE d.id=$1")
        .bind(failing).fetch_one(pool).await?;
    // No agent answers here, so the delivery is held for the agent to come back and keeps
    // its retry budget.
    assert_eq!(
        (attempts, failure.as_deref()),
        (0, Some("agent_unreachable")),
        "the unreached delivery is held, not charged: {dispatched:?}"
    );
    assert!(hold.is_some(), "a failed send keeps the deferral");
    sqlx::query("DELETE FROM team_deliveries WHERE id=$1")
        .bind(failing)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_work SET state=$2,progress=$3 WHERE thread_id=$1")
        .bind(t.thread)
        .bind(lifecycle)
        .bind(progress)
        .execute(pool)
        .await?;
    // An ask racing a delivery being sent is refused, never waited on, and records
    // nothing: the turn that delivery starts asks again.
    used(1, 61).execute(pool).await?;
    let mut admitting = pool.begin().await?;
    assert!(admission_ready(&mut admitting, t.thread).await?);
    let mut tx = pool.begin().await?;
    let racing = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        request_suspension(&mut tx, &gen1, &request),
    )
    .await;
    assert!(
        matches!(racing, Ok(Err(AppError::Conflict(_)))),
        "an ask racing a delivery is refused: {racing:?}"
    );
    tx.rollback().await?;
    delivered(&mut admitting, t.thread).await?;
    admitting.commit().await?;
    let after: (String, bool, bool) = sqlx::query_as(asked).bind(t.thread).fetch_one(pool).await?;
    assert_eq!(
        after,
        ("active".into(), false, false),
        "the turn starts with no ask and no deferral"
    );
    // A hold the backstop started with no ask is not a pause in waiting.
    used(1, 1).execute(pool).await?;
    assert_eq!(
        Box::pin(status(state, t.actor, t.org, t.thread)).await?["workspace"]["previewHeld"],
        false
    );
    used(11, 0).execute(pool).await?;
    sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
        .bind(t.thread)
        .bind(observed)
        .execute(pool)
        .await?;
    Ok(runner)
}

/// Generation 1's cards while no later generation has declared: every preview names
/// its start command, so all of them open, and a wake restarts them all.
const SLEEPING: [(i64, i64, bool, bool); 4] = [
    (1, 3000, true, true),
    (1, 3001, true, true),
    (1, 3002, true, true),
    (1, 3003, true, true),
];

/// A sleeping thread keeps its previews' links, and opening one asks for one wake,
/// like a delivery. A completed thread's stay the same while it is retained: idle
/// under 14 days, never lost. Then it retires and its previews stop.
pub(super) async fn woken(
    state: &AppState,
    pool: &PgPool,
    t: &Thread,
    runner: Uuid,
) -> anyhow::Result<()> {
    assert_eq!(
        cards(state, t, runner).await?,
        SLEEPING,
        "a suspended thread keeps every preview's link"
    );
    assert!(
        matches!(
            resolve(state, runner, t.thread, 3004).await,
            Err(AppError::NotFound)
        ),
        "a port no generation declared is not found"
    );
    // A woken thread declares its previews and suspends again as its starter, so a
    // starter without an active grant leaves nothing to open and nothing to wake.
    let expires: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE agent_connections n SET expires_at=now()-interval '1 minute' FROM agent_connections o WHERE n.id=$1 AND o.id=n.id RETURNING o.expires_at",
    )
    .bind(t.grant)
    .fetch_one(pool)
    .await?;
    let ended = SLEEPING.map(|(generation, port, ..)| (generation, port, false, false));
    assert_eq!(cards(state, t, runner).await?, ended);
    assert!(
        matches!(
            resolve(state, runner, t.thread, 3000).await,
            Err(AppError::NotFound)
        ),
        "a member's open does not wake a thread its starter can no longer run"
    );
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("stop", "suspended")
    );
    sqlx::query("UPDATE agent_connections SET expires_at=$2 WHERE id=$1")
        .bind(t.grant)
        .bind(expires)
        .execute(pool)
        .await?;
    let last_use = || async {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT last_preview_at FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(t.thread)
        .fetch_one(pool)
        .await
    };
    let before = last_use().await?;
    // Pointing at the link wakes the sandbox, but only an open counts as use.
    let pointed = crate::team_work::preview::locate(state, runner, t.thread, 3000, false).await?;
    assert_eq!(pointed["ready"], false);
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("run", "suspended")
    );
    assert_eq!(last_use().await?, before, "pointing is not use");
    let resolved = resolve(state, runner, t.thread, 3000).await?;
    assert_eq!(resolved["ready"], false);
    assert!(last_use().await? > before, "opening is use");
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=NULL WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    let lifecycle: String = sqlx::query_scalar(
        "UPDATE team_work w SET state='completed' FROM team_work o WHERE w.thread_id=$1 AND o.thread_id=w.thread_id RETURNING o.state",
    )
    .bind(t.thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("stop", "suspended"),
        "a completed thread used within 14 days stays stopped, not retired"
    );
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(t.grant)
        .execute(pool)
        .await?;
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("retire", "suspended"),
        "retention ends with the starter's grant"
    );
    sqlx::query("UPDATE agent_connections SET revoked_at=NULL WHERE id=$1")
        .bind(t.grant)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE users SET active=false WHERE id=$1")
        .bind(t.actor)
        .execute(pool)
        .await?;
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("retire", "suspended"),
        "and with its starter's account"
    );
    sqlx::query("UPDATE users SET active=true WHERE id=$1")
        .bind(t.actor)
        .execute(pool)
        .await?;
    assert_eq!(
        cards(state, t, runner).await?,
        SLEEPING,
        "a retained thread keeps every preview's link"
    );
    let resolved = resolve(state, runner, t.thread, 3000).await?;
    assert_eq!(resolved["ready"], false);
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("run", "suspended"),
        "opening a retained thread's preview wakes it"
    );
    // The wake may wait long, for example for a running slot: its sandbox stays, and so do
    // the links.
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=now()-interval '16 minutes' WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("run", "suspended"),
        "a wake that only takes long keeps its sandbox"
    );
    assert_eq!(cards(state, t, runner).await?, SLEEPING);
    let replaced = json!({"action":"activate","threadId":t.thread,"generation":2,"sandboxId":"sandbox-elsewhere",
        "sandboxName":"tm-contract","routeUrl":"http://127.0.0.1:18816/sandboxes/tm-contract/"});
    assert!(
        matches!(
            lifecycle_action(state, &replaced).await,
            Err(AppError::Conflict(_))
        ),
        "a completed thread never continues in another sandbox"
    );
    let continued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND recovery_generation IS NOT NULL",
    )
    .bind(t.thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(continued, 0, "and queues no continuation");
    // The owner offered another sandbox because its own is gone, so the wake retires it
    // instead of waking it forever.
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=now()-interval '16 minutes' WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    resolve(state, runner, t.thread, 3000).await.ok();
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("retire", "suspended"),
        "a wake that never lands retires the thread, however often it is opened"
    );
    assert_eq!(
        cards(state, t, runner).await?,
        SLEEPING.map(|(generation, port, ..)| (generation, port, false, false))
    );
    let used: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE team_delivery_environments SET wake_requested_at=NULL,last_preview_at=now()-interval '15 days' WHERE thread_id=$1 RETURNING last_preview_at+interval '15 days'",
    )
    .bind(t.thread)
    .fetch_one(pool)
    .await?;
    let stopped = SLEEPING.map(|(generation, port, ..)| (generation, port, false, false));
    assert_eq!(
        cards(state, t, runner).await?,
        stopped,
        "after 14 days idle its previews have stopped"
    );
    assert!(matches!(
        resolve(state, runner, t.thread, 3000).await,
        Err(AppError::NotFound)
    ));
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("retire", "suspended"),
        "and the owner deletes its sandbox"
    );
    // A failed thread's previews follow the same retention as a completed one's.
    sqlx::query("UPDATE team_work SET state='failed' WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    assert_eq!(
        cards(state, t, runner).await?,
        stopped,
        "a failed thread idle 14 days opens no preview"
    );
    assert!(
        matches!(
            resolve(state, runner, t.thread, 3000).await,
            Err(AppError::NotFound)
        ),
        "and its link no longer wakes it"
    );
    sqlx::query("UPDATE team_delivery_environments SET last_preview_at=$2 WHERE thread_id=$1")
        .bind(t.thread)
        .bind(used)
        .execute(pool)
        .await?;
    assert_eq!(
        cards(state, t, runner).await?,
        SLEEPING,
        "a failed thread used within 14 days keeps every preview's link"
    );
    assert_eq!(
        resolve(state, runner, t.thread, 3000).await?["ready"],
        false
    );
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("run", "suspended"),
        "and opening one wakes it"
    );
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=NULL WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    sqlx::query(
        "UPDATE team_delivery_environments SET phase='lost',last_preview_at=$2 WHERE thread_id=$1",
    )
    .bind(t.thread)
    .bind(used)
    .execute(pool)
    .await?;
    assert_eq!(cards(state, t, runner).await?, stopped);
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("retire", "lost"),
        "a lost completed thread retires"
    );
    sqlx::query("UPDATE team_delivery_environments SET phase='suspended' WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
        .bind(t.thread)
        .bind(lifecycle)
        .execute(pool)
        .await?;
    Ok(())
}

/// The owner restarts every preview of the latest generation. Those stay open until
/// the new generation's agent declares again.
pub(super) async fn restored(
    state: &AppState,
    t: &Thread,
    runner: Uuid,
    activation: &Value,
) -> anyhow::Result<()> {
    assert_eq!(
        activation["previews"],
        json!(
            [(3000, "web"), (3001, "api"), (3002, "web"), (3003, "web")]
                .map(|(port, name)| json!({"port":port,"name":name,"start":START}))
        )
    );
    assert_eq!(
        activation["session"],
        json!({"organizationId":t.org,"actorId":t.actor,
        "externalGrantId":t.grant,"sessionId":activation["bindingId"]}),
        "the runtime's session is named by its binding, not the harness session"
    );
    assert_eq!(
        cards(state, t, runner).await?,
        SLEEPING,
        "the waking generation has not declared yet"
    );
    let resolved = resolve(state, runner, t.thread, 3000).await?;
    assert_eq!(
        (&resolved["ready"], &resolved["sandbox_name"]),
        (&json!(false), &json!("tm-contract")),
        "a waking preview is starting, not refused"
    );
    let b2: Uuid = serde_json::from_value(activation["bindingId"].clone())?;
    let (gen2, _) = active(state, b2).await?;
    open(state, &gen2, &declare(3000, "p-wake"))
        .await
        .map_err(|error| anyhow::anyhow!("the woken agent declares again: {error:?}"))?;
    let mut superseded = SLEEPING
        .map(|(generation, port, ..)| (generation, port, false, false))
        .to_vec();
    superseded.push((gen2.generation, 3000, true, true));
    assert_eq!(
        cards(state, t, runner).await?,
        superseded,
        "a later declaration supersedes the earlier generation's previews"
    );
    Ok(())
}

/// The runtime after a wake. Reading the transcript ends the session the old sandbox
/// held (`sandbox_replaced`), yet the woken generation still declares its restored
/// previews and asks to suspend outside any turn, on its own binding key. Nothing else
/// is admitted that way, and the previous generation's key is refused.
pub(super) async fn runtime_after_wake(
    state: &AppState,
    pool: &PgPool,
    t: &Thread,
    k1: &str,
    winner: &Value,
    bearer: &str,
) -> anyhow::Result<()> {
    use axum::http::StatusCode;
    use tower::ServiceExt;
    let app = crate::router(state.clone());
    let b2: Uuid = serde_json::from_value(winner["bindingId"].clone())?;
    let k2 = winner["key"].as_str().unwrap();
    // The runtime signs with the session its activation named.
    let session = winner["session"]["sessionId"].as_str().unwrap();
    let call = |binding: Uuid, key: &str, capability: &str, arguments: &Value| {
        let request = axum::http::Request::post(format!(
            "/internal/agent/conversations/{}/operations",
            t.conversation
        ))
        .header("content-type", "application/json")
        .header(
            "x-adam-tool-assertion",
            signed(key, t.org, t.conversation, t.actor, t.grant, session),
        )
        .header("authorization", format!("Bearer {bearer}"))
        .header(BINDING_HEADER, binding.to_string())
        .body(axum::body::Body::from(
            json!({"capability":capability,"arguments":arguments}).to_string(),
        ))
        .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.map(|r| r.status()) }
    };
    sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1")
        .bind(t.conversation)
        .execute(pool)
        .await?;
    let declared = declare(3000, "p-wake");
    // A generation that does not match is refused by the handler, after authority.
    let suspend = json!({"operationId":"runtime-suspend","generation":winner["generation"].as_i64().unwrap() + 1,
        "draftCheckpoint":"a".repeat(64)});
    assert_eq!(
        call(b2, k2, "team.preview", &declared).await?,
        StatusCode::OK,
        "the woken generation declares its restored preview"
    );
    assert_eq!(
        call(b2, k2, "team.suspend", &suspend).await?,
        StatusCode::CONFLICT,
        "the woken generation's suspension reaches its handler"
    );
    for capability in ["team.get", "team.progress", "knowledge.read"] {
        assert_eq!(
            call(b2, k2, capability, &json!({})).await?,
            StatusCode::FORBIDDEN,
            "{capability} still needs the conversation's current session"
        );
    }
    for (binding, label) in [(t.binding, "its own binding"), (b2, "the current binding")] {
        for (capability, arguments) in [("team.preview", &declared), ("team.suspend", &suspend)] {
            let status = call(binding, k1, capability, arguments).await?;
            assert!(
                matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
                "generation 1's key on {label} is refused for {capability}: {status}"
            );
        }
    }
    sqlx::query("UPDATE agent_conversations SET harness_session_id='minion-session' WHERE id=$1")
        .bind(t.conversation)
        .execute(pool)
        .await?;
    Ok(())
}
