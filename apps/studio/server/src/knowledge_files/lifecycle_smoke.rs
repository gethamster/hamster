//! PostgreSQL + S3 contract for ADR 0007: decision lifecycle in files, retrieval,
//! traversal, context preparation and delivery binding. Actors call the same
//! boundaries as agent grants and Studio; no model or client is involved.
use super::*;
use sqlx::PgPool;
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_knowledge_lifecycle_retrieval_context_and_binding() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create("knowledge_lifecycle", 8).await?;
    let pool = scratch.pool();
    let result = exercise(&pool, url.clone()).await;
    // Dropping six full Studio schemas at once exhausts the default Postgres
    // lock table. Serialize only teardown, after every scheduling assertion.
    use sqlx::Connection;
    let mut cleanup = sqlx::PgConnection::connect(&url).await?;
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('knowledge_lifecycle_cleanup', 0))")
        .execute(&mut cleanup)
        .await?;
    scratch.drop().await?;
    cleanup.close().await?;
    result
}

fn okf(kind: &str, title: &str, extension: &str, body: &str) -> String {
    format!("---\ntype: {kind}\ntitle: {title:?}\nsupabuild:\n{extension}---\n{body}\n")
}

struct World {
    state: AppState,
    storage: Storage,
    org: Uuid,
    project: Uuid,
    owner: Uuid,
    a: Grant,
    b: Grant,
}

impl World {
    async fn agent(&self, grant: &Grant, op: &str, args: Value) -> AppResult<Value> {
        execute_with_storage(&self.state, grant, op, &args, &self.storage).await
    }
    async fn files(&self) -> anyhow::Result<(Uuid, Vec<Value>)> {
        let read = self.agent(&self.a, "knowledge.read", json!({})).await?;
        Ok((
            serde_json::from_value(read["revision"].clone())?,
            read["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| json!({"id":f["id"],"path":f["path"],"content":f["content"]}))
                .collect(),
        ))
    }
    async fn publish(&self, grant: &Grant, op: &str, add: Vec<Value>) -> AppResult<Value> {
        let (head, mut files) = self.files().await.map_err(AppError::Internal)?;
        files.retain(|f| !add.iter().any(|a| a["id"] == f["id"]));
        files.extend(add);
        self.agent(
            grant,
            "knowledge.publish",
            json!({"operationId":op,"expectedRevision":head,"files":files}),
        )
        .await
    }
    async fn decide(&self, op: &str, file: Uuid, revision: Uuid, action: &str) -> AppResult<Value> {
        let mut tx = self.state.pool.begin().await?;
        let result = acceptance::decide_tx(
            &self.state,
            &mut tx,
            self.owner,
            self.org,
            self.project,
            None,
            op,
            acceptance::Decide {
                file_id: file,
                revision,
                action: action.into(),
                rationale: format!("{action} after review"),
            },
            acceptance::Channel::Studio,
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }
    async fn head(&self) -> anyhow::Result<Uuid> {
        Ok(head(&self.state, self.project).await?.unwrap())
    }
}

fn ids(values: &Value) -> Vec<String> {
    values
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| v["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn exercise(pool: &PgPool, url: String) -> anyhow::Result<()> {
    studio_db::migrate(pool).await?;
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "knowledge-lifecycle".into(),
            smoke_token: Some("knowledge-smoke".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (owner, member) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (user, name) in [(owner, "Person A"), (member, "Person B")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Product','product')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    // Member B holds the custom Editor role: it publishes proposals but cannot decide.
    crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
    let editor_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
        .bind(editor_grant).bind(org).bind(project).bind(member).execute(&mut *tx).await?;
    let mut grants = Vec::new();
    for (user, client) in [(owner, "claude-code"), (member, "codex")] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,'Lifecycle',$6,now()+interval '1 hour')")
            .bind(id).bind(user).bind(org).bind(project).bind(client).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        grants.push(Grant {
            id,
            actor_id: user,
            org_id: org,
            project_id: project,
            client_id: client.into(),
        });
    }
    tx.commit().await?;
    let b = grants.pop().unwrap();
    let a = grants.pop().unwrap();
    let w = World {
        state,
        storage: Storage::configured()?,
        org,
        project,
        owner,
        a,
        b,
    };

    // Regression (JOURNEY-01 trial 1): an empty project is an empty corpus.
    let empty = w
        .agent(&w.b, "knowledge.search", json!({"query":"anything"}))
        .await?;
    assert_eq!(empty["results"], json!([]));
    assert!(empty["revision"].is_null());
    let none = w
        .agent(&w.b, "knowledge.context", json!({"request":"anything"}))
        .await?;
    assert_eq!(none["applicableDecisions"], json!([]));

    // Person A's agent teaches a decision; an unrelated control and the method.
    let (decision, control, method, feature, scope) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let first = w.agent(&w.a, "knowledge.publish", json!({"operationId":"seed","expectedRevision":null,"files":[
        {"id":decision,"path":"decisions/review-checks.md","content":okf("Decision","Reviewer settings keep mandatory org checks","  status: proposed\n  applies_to: [reviewer-settings]\n  rationale: Org checks protect every repository.\n","Repository reviewer settings cannot disable the organization's mandatory checks.")},
        {"id":control,"path":"decisions/spelling.md","content":okf("Decision","Release notes use British spelling","  status: proposed\n","Write colour, organisation and behaviour in release notes.")},
        {"id":method,"path":"method/delivery.md","content":okf("Method","Delivery method","  status: proposed\n","Validate in a browser and retain a screenshot before reporting done.")},
        {"id":feature,"path":"features/reviewer-settings.md","content":okf("Feature","Reviewer settings page","  links:\n    - rel: constrained_by\n      target: ../decisions/review-checks.md\n","Per-repository reviewer configuration.")},
    ]})).await?;
    let r1: Uuid = serde_json::from_value(first["revision"].clone())?;
    // A listing gives each document the same one-line snippet search does, from the body.
    let listed = w
        .agent(&w.a, "knowledge.list", json!({"types":["decision"]}))
        .await?;
    let spelling = listed["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == json!(control))
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(
        spelling["snippet"],
        "Write colour, organisation and behaviour in release notes."
    );

    // Agents cannot self-accept.
    let forged = w
        .publish(&w.a, "forge", vec![json!({"id":Uuid::new_v4(),"path":"decisions/forged.md","content":okf("Decision","Forged","  status: accepted\n","x")})])
        .await;
    assert!(matches!(forged, Err(AppError::Invalid(_))), "{forged:?}");

    // Person A accepts in Studio at the exact reviewed revision; replay is stable.
    let accepted = w.decide("accept-decision", decision, r1, "accept").await?;
    let replay = w.decide("accept-decision", decision, r1, "accept").await?;
    assert_eq!(replay["revision"], accepted["revision"]);
    assert_eq!(replay["replayed"], json!(true));
    let r2: Uuid = serde_json::from_value(accepted["revision"].clone())?;
    // Another document's decision moved the head, not this one's text: a decision reviewed
    // at the older revision applies at the head.
    let rebased = w
        .decide("accept-control-stale", control, r1, "accept")
        .await?;
    assert_eq!(rebased["reviewedRevision"], json!(r2));
    assert_eq!(rebased["action"], "accept");
    let again = w
        .decide("accept-control", control, w.head().await?, "accept")
        .await?;
    assert_eq!(again["unchanged"], json!(true));
    w.decide("accept-method", method, w.head().await?, "accept")
        .await?;
    let decided = w
        .agent(&w.a, "knowledge.get", json!({"id":decision}))
        .await?;
    assert_eq!(decided["document"]["standing"], "accepted");
    let content = decided["document"]["content"].as_str().unwrap();
    assert!(content.contains(&format!("decided_revision: {r1}")));
    let via = format!("decided_via: {}", acceptance::Channel::Studio.as_str());
    assert!(content.contains(&via), "{content}");

    // Accepted bytes are immutable to agents, including removal. An edit becomes the document's
    // pending version instead (decision 8a7ff55c, rule 5b): the accepted text stays.
    let (_, current) = w.files().await?;
    let mut edited: Vec<Value> = current.clone();
    for f in &mut edited {
        if f["id"] == json!(decision) {
            f["content"] = json!(f["content"].as_str().unwrap().replace("cannot", "can"));
        }
    }
    let changed = w
        .agent(&w.a, "knowledge.publish", json!({"operationId":"edit-accepted","expectedRevision":w.head().await?,"files":edited}))
        .await?;
    let still = w
        .agent(&w.a, "knowledge.get", json!({"id":decision}))
        .await?;
    assert_eq!(
        still["document"]["content"], decided["document"]["content"],
        "{changed}"
    );
    let pending = changed["changed"]
        .as_array()
        .and_then(|c| {
            c.iter()
                .find(|f| f["path"].as_str().is_some_and(|p| p.contains("-pending-")))
        })
        .unwrap_or_else(|| panic!("{changed}"));
    let pending = w
        .agent(&w.a, "knowledge.get", json!({"id":pending["id"]}))
        .await?;
    assert_eq!(pending["document"]["standing"], "proposed", "{pending}");
    // Leave the pending version out of what follows, as a person rejecting it would.
    let rejected = w
        .decide(
            "edit-accepted-reject",
            serde_json::from_value(pending["document"]["id"].clone())?,
            w.head().await?,
            "reject",
        )
        .await?;
    assert_eq!(rejected["action"], "reject", "{rejected}");
    let removed: Vec<Value> = current
        .iter()
        .filter(|f| f["id"] != json!(decision))
        .cloned()
        .collect();
    let removal = w
        .agent(&w.a, "knowledge.publish", json!({"operationId":"remove-accepted","expectedRevision":w.head().await?,"files":removed}))
        .await;
    assert!(matches!(removal, Err(AppError::Conflict(_))), "{removal:?}");

    // Person B searches without any lookup key; the control does not match.
    let request = "Make the org checks optional per repository in reviewer settings";
    let found = w
        .agent(
            &w.b,
            "knowledge.search",
            json!({"query":request,"standing":"accepted"}),
        )
        .await?;
    assert_eq!(found["results"][0]["id"], json!(decision));
    assert!(!ids(&found["results"]).contains(&control.to_string()));
    let looked = w
        .agent(&w.b, "knowledge.get", json!({"id":decision}))
        .await?;
    // The rejected pending version above also links here, as `revises`.
    let constrained = looked["links"]["backlinks"]
        .as_array()
        .and_then(|links| links.iter().find(|l| l["rel"] == "constrained_by"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(constrained["document"]["id"], json!(feature));
    let walk = w
        .agent(
            &w.b,
            "knowledge.neighbors",
            json!({"id":feature,"depth":2,"direction":"out"}),
        )
        .await?;
    assert_eq!(walk["neighbors"][0]["document"]["id"], json!(decision));
    assert_eq!(walk["neighbors"][0]["rel"], "constrained_by");

    let package = w
        .agent(&w.b, "knowledge.context", json!({"request":request}))
        .await?;
    let applicable = ids(&package["applicableDecisions"]);
    assert!(applicable.contains(&decision.to_string()), "{package}");
    assert!(
        !applicable.contains(&control.to_string()),
        "unrelated control leaked: {package}"
    );
    assert_eq!(ids(&package["method"]), vec![method.to_string()]);
    assert!(package["bytes"].as_u64().unwrap() < 32 * 1024);

    // B proposes a replacement; accepted guidance stays effective meanwhile.
    let replacement = Uuid::new_v4();
    w.publish(&w.b, "propose-replacement", vec![json!({"id":replacement,"path":"decisions/optional-checks.md","content":okf("Decision","Repositories may make org checks optional","  status: proposed\n  applies_to: [reviewer-settings]\n",&format!("Supersedes the mandatory rule for opted-in repositories.\n\nsupabuild.supersedes: {decision}"))})]).await?;
    let (_, files) = w.files().await?;
    let mut with_link = files.clone();
    for f in &mut with_link {
        if f["id"] == json!(replacement) {
            f["content"] = json!(okf(
                "Decision",
                "Repositories may make org checks optional",
                &format!(
                    "  status: proposed\n  applies_to: [reviewer-settings]\n  supersedes: {decision}\n"
                ),
                "Supersedes the mandatory rule for opted-in repositories."
            ));
        }
    }
    w.agent(&w.b, "knowledge.publish", json!({"operationId":"link-replacement","expectedRevision":w.head().await?,"files":with_link})).await?;
    let pending = w
        .agent(&w.b, "knowledge.context", json!({"request":request}))
        .await?;
    let current = pending["applicableDecisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == json!(decision))
        .cloned()
        .unwrap();
    assert_eq!(current["standing"], "accepted");
    assert_eq!(current["pendingReplacements"][0]["id"], json!(replacement));
    assert!(ids(&pending["openProposals"]).contains(&replacement.to_string()));
    let still = w
        .agent(
            &w.b,
            "knowledge.search",
            json!({"query":request,"standing":"accepted"}),
        )
        .await?;
    assert_eq!(still["results"][0]["id"], json!(decision));

    // B cannot decide; only the approving human through Studio.
    let mut tx = w.state.pool.begin().await?;
    let denied = acceptance::decide_tx(
        &w.state,
        &mut tx,
        member,
        org,
        project,
        None,
        "b-accepts",
        acceptance::Decide {
            file_id: replacement,
            revision: w.head().await?,
            action: "accept".into(),
            rationale: String::new(),
        },
        acceptance::Channel::Studio,
    )
    .await;
    tx.rollback().await?;
    assert!(matches!(denied, Err(AppError::Forbidden)), "{denied:?}");

    // Accepting the replacement supersedes the original in the files.
    let swap = w
        .decide("accept-replacement", replacement, w.head().await?, "accept")
        .await?;
    assert_eq!(swap["superseded"], json!([decision]));
    let old = w
        .agent(&w.b, "knowledge.get", json!({"id":decision}))
        .await?;
    assert_eq!(old["document"]["standing"], "historical");
    assert_eq!(old["document"]["status"], "superseded");
    let receipts = acceptance::receipts(&w.state, project, decision).await?;
    assert_eq!(receipts.as_array().unwrap().len(), 2, "{receipts}");
    assert!(
        receipts
            .as_array()
            .unwrap()
            .iter()
            .all(|receipt| receipt["channel"] == acceptance::Channel::Studio.as_str()),
        "{receipts}"
    );
    let after = w
        .agent(&w.b, "knowledge.context", json!({"request":request}))
        .await?;
    assert_eq!(
        ids(&after["applicableDecisions"])[0],
        replacement.to_string()
    );
    assert!(ids(&after["historical"]).contains(&decision.to_string()));

    // A rejected proposal becomes historical and never applies.
    let rejected = Uuid::new_v4();
    w.publish(&w.b, "propose-rejected", vec![json!({"id":rejected,"path":"decisions/no-checks.md","content":okf("Decision","Remove org checks from reviewer settings entirely","  status: proposed\n","Drop org checks.")})]).await?;
    w.decide("reject", rejected, w.head().await?, "reject")
        .await?;
    let gone = w
        .agent(&w.b, "knowledge.context", json!({"request":request}))
        .await?;
    assert!(!ids(&gone["applicableDecisions"]).contains(&rejected.to_string()));

    // Delivery binds the accepted scope, every applicable decision and the method.
    w.publish(&w.a, "scope", vec![json!({"id":scope,"path":"scope/optional-checks.md","content":okf("Scope","Optional org checks in reviewer settings","  status: proposed\n  applies_to: [reviewer-settings]\n","Add a per-repository opt-out toggle for org checks in reviewer settings.")})]).await?;
    let unaccepted = context::bind(&w.state, &w.a, scope, "Implement optional org checks").await;
    assert!(
        matches!(unaccepted, Err(AppError::Conflict(_))),
        "{unaccepted:?}"
    );
    w.decide("accept-scope", scope, w.head().await?, "accept")
        .await?;
    let binding = context::bind(&w.state, &w.a, scope, "Implement optional org checks").await?;
    assert_eq!(binding["revision"], json!(w.head().await?));
    assert_eq!(binding["scope"]["fileId"], json!(scope));
    let bound = binding["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["fileId"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(bound.contains(&replacement.to_string()), "{binding}");
    assert!(
        !bound.contains(&control.to_string()) && !bound.contains(&decision.to_string()),
        "{binding}"
    );
    assert_eq!(binding["method"][0]["fileId"], json!(method));
    assert!(binding["scope"]["contentSha256"].as_str().unwrap().len() == 64);
    // A delegated delivery sandbox starts with the thread's guidance and an index at the bound
    // revision, and Chief's references are pinned at that same revision (ADR 0008).
    let revision: Uuid = serde_json::from_value(binding["revision"].clone())?;
    let pinned =
        crate::team_work::knowledge_bundle::pin(&w.state, w.a.project_id, revision, &[decision])
            .await?;
    assert_eq!(pinned[0]["fileId"], json!(decision));
    assert!(
        crate::team_work::knowledge_bundle::pin(
            &w.state,
            w.a.project_id,
            revision,
            &[Uuid::new_v4()]
        )
        .await
        .is_err(),
        "an unpublished reference is refused"
    );
    let start =
        crate::team_work::knowledge_bundle::guidance_and_index(&w.state, w.a.project_id, &binding)
            .await?;
    assert_eq!(start["revision"], binding["revision"]);
    let files = start["files"].as_array().unwrap();
    let delivered: Vec<&str> = files.iter().filter_map(|f| f["fileId"].as_str()).collect();
    for required in [scope, replacement, method] {
        assert!(
            delivered.contains(&required.to_string().as_str()),
            "{required} missing from {start}"
        );
    }
    assert!(files.iter().any(|f| f["path"] == "INDEX.md"), "{start}");
    assert!(files.iter().any(|f| f["path"] == ".revision"), "{start}");
    // Draft trees (ADR 0007): one member's two Chief conversations recover
    // independently; a concurrent publication is refused, never overwritten.
    let mut conversations = Vec::new();
    for (actor, op) in [(owner, "a-one"), (owner, "a-two"), (member, "b-one")] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
            .bind(id).bind(org).bind(project).bind(actor).execute(pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$5,'system-agent')")
            .bind(id).bind(org).bind(project).bind(actor).bind(op).execute(pool).await?;
        let mut ctx =
            crate::intelligence::browser_context(&w.state, actor, org, Some(project)).await?;
        ctx.conversation_id = Some(id);
        ctx.project_id = Some(project);
        conversations.push(ctx);
    }
    native_decision(&w, &conversations[0], &conversations[2]).await?;
    let draft = |ctx: &crate::intelligence::ExecutionContext, args: Value| {
        let state = w.state.clone();
        let ctx = ctx.clone();
        async move { execute_native(&state, &ctx, "knowledge.draft", &args).await }
    };
    let base = w.head().await?;
    let tree = |n: &str| json!([{"id":Uuid::new_v4(),"path":format!("drafts/{n}.md"),"content":format!("---\ntype: Note\n---\n{n}")}]);
    let (one, two) = (tree("one"), tree("two"));
    draft(
        &conversations[0],
        json!({"action":"save","operationId":"s1","baseRevision":base,"files":one}),
    )
    .await?;
    draft(
        &conversations[1],
        json!({"action":"save","operationId":"s2","baseRevision":base,"files":two}),
    )
    .await?;
    let r1 = draft(&conversations[0], json!({"action":"restore"})).await?;
    let r2 = draft(&conversations[1], json!({"action":"restore"})).await?;
    assert_eq!(r1["files"][0]["path"], "drafts/one.md", "{r1}");
    assert_eq!(r2["files"][0]["path"], "drafts/two.md", "{r2}");
    assert_eq!(r1["treeId"], json!(conversations[0].conversation_id));
    assert_ne!(r1["treeId"], r2["treeId"]);
    let fresh = draft(&conversations[2], json!({"action":"restore"})).await?;
    assert!(
        fresh["checkpoint"].is_null(),
        "another member's tree is never restored"
    );

    // Two sessions publish from the same base; the second is refused, not merged.
    let (_, files) = w.files().await?;
    let mut first_copy = files.clone();
    first_copy
        .push(json!({"id":Uuid::new_v4(),"path":"notes/a.md","content":"---\ntype: Note\n---\nA"}));
    let mut second_copy = files.clone();
    second_copy
        .push(json!({"id":Uuid::new_v4(),"path":"notes/b.md","content":"---\ntype: Note\n---\nB"}));
    let race_base = w.head().await?;
    w.agent(
        &w.a,
        "knowledge.publish",
        json!({"operationId":"race-a","expectedRevision":race_base,"files":first_copy}),
    )
    .await?;
    let lost = w
        .agent(
            &w.b,
            "knowledge.publish",
            json!({"operationId":"race-b","expectedRevision":race_base,"files":second_copy}),
        )
        .await;
    assert!(matches!(lost, Err(AppError::Conflict(_))), "{lost:?}");

    let finance_scope = graph_aware_context(&w, control).await?;
    learning_loop(&w, finance_scope).await?;
    provenance(&w).await?;
    let amended = amendments(&w).await?;
    revisions(&w).await?;
    linked_document_permissions(&w, &conversations[0], &conversations[2]).await?;

    automatic_maintenance(&w).await?;
    review_progress(&w, conversations[0].conversation_id.unwrap()).await?;

    // Revocation: B loses project access (the participant grant B gained as a participant,
    // and the Editor grant from setup); drafts and publication stop at once.
    let mut tx = pool.begin().await?;
    w.state
        .authz
        .grant_participant(&mut tx, org, project, owner, member, true)
        .await?;
    tx.commit().await?;
    crate::authz::remove_grant_as(&w.state, owner, org, editor_grant).await?;
    let saved = draft(
        &conversations[2],
        json!({"action":"save","operationId":"s3","baseRevision":base,"files":tree("three")}),
    )
    .await;
    assert!(saved.is_err(), "revoked member saved a draft: {saved:?}");
    assert!(
        draft(&conversations[2], json!({"action":"restore"}))
            .await
            .is_err()
    );
    let published = w.publish(&w.b, "after-revoke", vec![json!({"id":Uuid::new_v4(),"path":"notes/c.md","content":"---\ntype: Note\n---\nC"})]).await;
    assert!(
        published.is_err(),
        "revoked member published: {published:?}"
    );
    assert!(
        w.agent(&w.b, "knowledge.search", json!({"query":"org checks"}))
            .await
            .is_err()
    );
    // A member without edit permission can't amend, even a document they read before.
    let denied = w
        .agent(
            &w.b,
            "knowledge.amend",
            amend_args(
                "amend-revoked",
                amended,
                w.head().await?,
                "Wait 30 minutes.",
            ),
        )
        .await;
    assert!(matches!(denied, Err(AppError::Forbidden)), "{denied:?}");
    human_creation(&w).await?;
    agents_cannot_plant_a_decision(&w).await?;
    println!(
        "LIFECYCLE_PROOF {}",
        json!({"decision":decision,"replacement":replacement,"control":control,"binding":binding})
    );
    Ok(())
}

const MIXED_LESSON_RULE: &str = "**Nothing else changes.** Decisions and methods are still bound as before, the cap stays at 8 with the rest counted, and lessons still apply without an accept.";
const NEW_LESSON_CAP: &str = "Cap session-start lessons at ≤2 full lessons (≤2,400 chars) and ≤5 one-liners; 0 at start is normal when nothing strongly fits.";

/// Drive the actual knowledge read and publication callbacks without a model.
/// Model accounting and the signed session are exercised on the running stack.
async fn review_fixture(
    state: &AppState,
    run_id: Uuid,
    project: Uuid,
    _window: chrono::DateTime<chrono::Utc>,
    trigger: &'static str,
) -> AppResult<maintenance::TickOutcome> {
    let (actor,org):(Uuid,Uuid)=sqlx::query_as("SELECT granted_by,org_id FROM knowledge_maintenance_projects g JOIN projects p ON p.id=g.project_id WHERE g.project_id=$1")
        .bind(project).fetch_one(&state.pool).await?;
    let mut context =
        crate::intelligence::browser_context(state, actor, org, Some(project)).await?;
    let conversation = Uuid::new_v4();
    context.conversation_id = Some(conversation);
    context.capabilities = maintenance::CAPABILITIES.map(String::from).to_vec();
    sqlx::query("UPDATE knowledge_maintenance_runs SET conversation_id=$2 WHERE id=$1")
        .bind(run_id)
        .bind(conversation)
        .execute(&state.pool)
        .await?;
    let read = maintenance::execute(state, &context, "knowledge.dream_read", json!({})).await?;
    let docs = read["documents"].as_array().unwrap();
    if trigger == "manual" {
        assert_eq!(read["priorityPairs"], json!([]), "An undo remains settled");
        let prior:Uuid = sqlx::query_scalar(
            "SELECT id FROM knowledge_maintenance_reviews WHERE project_id=$1 AND result_revision IS NOT NULL"
        ).bind(project).fetch_one(&state.pool).await?;
        assert!(matches!(
            maintenance::execute(
                state,
                &context,
                "knowledge.dream_undo",
                json!({"receipt":prior})
            )
            .await,
            Err(AppError::Forbidden)
        ));
    }
    let mut changes = Vec::new();
    if trigger == "scheduled" && docs.iter().any(|d| d["id"] == json!(Uuid::from_u128(24))) {
        let a = Uuid::from_u128(24);
        let b = Uuid::from_u128(25);
        assert!(docs[0]["passages"].as_str().unwrap().starts_with("@1 "));
        assert!(
            !docs[0]["passages"]
                .as_str()
                .unwrap()
                .contains("Not operative")
        );
        assert_eq!(read["priorityPairs"], json!([]));
        assert!(read.to_string().len() < 64 * 1024);
        assert_eq!(read["nextBatchOffset"], 1);
        // Neither skipping a page nor submitting early may settle the pair.
        assert!(
            maintenance::execute(state, &context, "knowledge.dream_read", json!({"offset":2}))
                .await
                .is_err()
        );
        assert!(
            maintenance::execute(
                state,
                &context,
                "knowledge.dream_publish",
                json!({"changes":[]})
            )
            .await
            .is_err()
        );
        let last =
            maintenance::execute(state, &context, "knowledge.dream_read", json!({"offset":1}))
                .await?;
        assert_eq!(last["priorityPairs"], json!([[a, b]]));
        assert!(last.to_string().len() < 64 * 1024);
        assert_eq!(last["documents"][0]["id"], json!(b));
        assert!(last.get("nextBatchOffset").is_none());
        assert!(!docs.iter().any(|d| d["id"] == json!(Uuid::from_u128(23))));
        // A missing reference or a quote from an example must not settle the
        // comparison. The same run can still submit a corrected proposal.
        // The new lesson cap does not replace the binding or acceptance rules
        // on either side of the old cap. Even exact raw quotes must fail.
        assert!(docs[0]["passages"].as_str().unwrap().contains("~@4 "));
        for (before, after) in [
            ("@1", "@96"),
            ("@1", "Not operative here."),
            ("@4", "@1"),
            ("@3-4", "@1"),
            (MIXED_LESSON_RULE, NEW_LESSON_CAP),
            (
                "@4",
                "**Nothing else changes.** Decisions and methods are still bound as before, cap session-start lessons at ≤2 full lessons (≤2,400 chars) and ≤5 one-liners.",
            ),
            (
                "@4",
                "**Nothing else changes.** Decisions and methods are still bound as before, cap session-start lessons at 99, and lessons still apply without an accept.",
            ),
            ("the cap stays at 8 with the rest counted", "@1"),
        ] {
            assert!(matches!(
                maintenance::execute(
                    state,
                    &context,
                    "knowledge.dream_publish",
                    json!({"changes":[{"action":"repair","document":a,"evidence":b,
                        "before":before,"after":after,"reason":"The retention limit changed."}]}),
                )
                .await,
                Err(AppError::Invalid(message)) if message.contains("quotes")
            ));
        }
        // Citing a different passage cannot defer the one-number correction.
        // The refusal must leave this pair open for the same review.
        assert!(matches!(
            maintenance::execute(
                state,
                &context,
                "knowledge.dream_publish",
                json!({"changes":[{"action":"repair","document":a,"evidence":b,
                    "before":"@2","after":"?@1","reason":"The retention limit changed."}]}),
            )
            .await,
            Err(AppError::Invalid(message)) if message.contains("bucket 1 for 30 days")
        ));
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM knowledge_maintenance_reviews WHERE run_id=$1)"
            )
            .bind(run_id)
            .fetch_one(&state.pool)
            .await?
        );
        // A note uses two validated quotes and leaves the document untouched.
        changes.push(json!({"action":"repair","document":a,"evidence":b,
            "before":"@4","after":"?@1","reason":"The cap requires a broader amendment."}));
    }
    if trigger == "scheduled"
        && let Some(previews) = read["sweep"].as_array()
        && previews
            .iter()
            .any(|d| d["id"] == json!(Uuid::from_u128(21)))
    {
        let a = Uuid::from_u128(21);
        let b = Uuid::from_u128(22);
        assert!(previews.iter().any(|d| d["id"] == json!(b)));
        assert!(
            previews
                .iter()
                .all(|d| d["id"] != json!(Uuid::from_u128(23)))
        );
        assert!(read.to_string().len() < 4096);
        let full = maintenance::execute(
            state,
            &context,
            "knowledge.dream_read",
            json!({"document":a}),
        )
        .await?;
        assert_eq!(full["nextOffset"], 8000);
        changes.push(json!({"action":"consolidate","document":a,"evidence":b,"reason":"Both lessons cover bucket versioning."}));
    }
    let submitted = maintenance::execute(
        state,
        &context,
        "knowledge.dream_publish",
        json!({"changes":changes}),
    )
    .await?;
    sqlx::query(
        "UPDATE knowledge_maintenance_runs SET state='completed',finished_at=now() WHERE id=$1",
    )
    .bind(run_id)
    .execute(&state.pool)
    .await?;
    Ok(maintenance::TickOutcome::Ran {
        project,
        run_id,
        trigger,
        compared: changes.len() as i64,
        repaired: submitted["changes"].as_array().unwrap().len(),
        model_calls: 0,
    })
}

/// An ungranted project is untouched. With a grant the original URLs work,
/// the ordinary search has one answer, and undo is idempotent.
async fn automatic_maintenance(w: &World) -> anyhow::Result<()> {
    let a = Uuid::from_u128(21);
    let b = Uuid::from_u128(22);
    let hidden = Uuid::from_u128(23);
    let bytes = okf(
        "Lesson",
        "Quokka storage versioning",
        "  applies_to: [bucket]\n",
        &"Enable versioning on the repaired bucket.\n".repeat(800),
    );
    let docs = [a, b, hidden]
        .into_iter()
        .map(|id| json!({"id":id,"path":format!("documents/{id}.md"),"content":bytes}))
        .collect();
    w.publish(&w.a, "quokka-guidance", docs).await?;
    // Two real accepted decisions exercise the page boundary. Each passage
    // must be unique for the publication validator to accept it.
    let (old, new) = (Uuid::from_u128(24), Uuid::from_u128(25));
    for (id, days) in [(old, 7), (new, 30)] {
        let mut extension = String::from(
            "  status: proposed\n  applies_to: [bucket]\n  rationale: Bound archival storage.\n",
        );
        if id == new {
            extension.push_str(&format!(
                "  links:\n    - rel: references\n      target: {old}\n"
            ));
        }
        let mut body = (0..95)
            .map(|i| {
                if id == old && i == 3 {
                    return format!("4. {MIXED_LESSON_RULE}\n");
                }
                if id == new && i == 0 {
                    return format!("{NEW_LESSON_CAP}\n");
                }
                format!(
                    "Keep copies of bucket {i} for {days} days with this label {}.\n",
                    "x".repeat(320)
                )
            })
            .collect::<String>();
        body.push_str("## Examples\nNot operative here.");
        let text = okf(
            "Decision",
            &format!("Bucket retention {days}"),
            &extension,
            &body,
        );
        w.publish(
            &w.a,
            &format!("bucket-{days}"),
            vec![json!({"id":id,"path":format!("decisions/{id}.md"),"content":text})],
        )
        .await?;
        w.decide(&format!("accept-{days}"), id, w.head().await?, "accept")
            .await?;
    }
    let mut tx = w.state.pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id,data) VALUES($1,$2,$3,$3,'document',true,$4,$5)")
        .bind(hidden).bind(w.org).bind(w.project).bind(w.owner).bind(json!({"format":"okf","fileId":hidden,"projectId":w.project})).execute(&mut *tx).await?;
    w.state
        .authz
        .grant_owner_in_tx(&mut tx, w.org, hidden, w.owner)
        .await?;
    tx.commit().await?;
    let base = w.head().await?;
    maintenance::tick(&w.state).await?;
    assert_eq!(w.head().await?, base);
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let token = "m".repeat(43);
    let csrf = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,$4,'smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(w.owner).bind(digest(token.as_bytes())).bind(&csrf).execute(&w.state.pool).await?;
    let cookie = format!(
        "studio-session-{}={token}",
        &digest(b"http://localhost")[..12]
    );
    let path = format!("/api/v1/projects/{}/knowledge/maintenance", w.project);
    let http = |method: &str, path: &str, body: String| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("cookie", &cookie)
            .header("origin", "http://localhost")
            .header("x-studio-csrf", &csrf)
            .body(Body::from(body))
            .unwrap()
    };
    let app = studio::router().with_state(w.state.clone());
    let granted = app
        .clone()
        .oneshot(http(
            "PUT",
            &path,
            json!({"enabled":true,"comparisons":1}).to_string(),
        ))
        .await?;
    let status = granted.status();
    let receipt: Value =
        serde_json::from_slice(&to_bytes(granted.into_body(), 1024 * 1024).await?)?;
    assert!(status.is_success(), "{receipt}");
    assert_eq!(receipt["enabled"], true);
    let prior_graph = system_graph(&w.state, w.project).await?;
    let fingerprint = maintenance::fingerprint(&prior_graph.nodes[&old], &prior_graph.nodes[&new]);
    sqlx::query("INSERT INTO knowledge_maintenance_reviews(id,project_id,survivor,other_id,fingerprint,reviewed_revision,reason,model_used) VALUES($1,$2,$3,$4,$5,$6,'The accepted evidence did not establish a complete passage replacement.',true)")
        .bind(Uuid::new_v4()).bind(w.project).bind(old).bind(new).bind(fingerprint).bind(base).execute(&w.state.pool).await?;
    // Even with the normal sweep past both documents, the missed pair comes first.
    sqlx::query("UPDATE knowledge_maintenance_projects SET cursor_id=$2 WHERE project_id=$1")
        .bind(w.project)
        .bind(new)
        .execute(&w.state.pool)
        .await?;
    let (x, y) = tokio::join!(
        maintenance::run_due(&w.state, None, review_fixture),
        maintenance::run_due(&w.state, None, review_fixture)
    );
    assert!(matches!(
        (x?, y?),
        (
            maintenance::TickOutcome::Ran { .. },
            maintenance::TickOutcome::NoDueProject
        ) | (
            maintenance::TickOutcome::NoDueProject,
            maintenance::TickOutcome::Ran { .. }
        )
    ));
    assert_eq!(w.head().await?, base);
    let found = w.agent(&w.a, "knowledge.get", json!({"id":old})).await?;
    let notes: Vec<_> = found["discussion"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "comment")
        .collect();
    assert_eq!(notes.len(), 1);
    let body = notes[0]["body"].as_str().unwrap();
    assert!(body.contains(MIXED_LESSON_RULE) && body.contains(NEW_LESSON_CAP));
    assert!(body.contains("left unchanged"));
    assert!(!body.contains("The cap requires a broader amendment."));
    // A submitted note closes the prior pair. The next turn can sweep
    // duplicate lessons even at a budget of one.
    sqlx::query("UPDATE knowledge_maintenance_projects SET next_review=now(),cursor_id=$2 WHERE project_id=$1")
        .bind(w.project).bind(Uuid::from_u128(20)).execute(&w.state.pool).await?;
    assert!(matches!(
        maintenance::run_due(&w.state, None, review_fixture).await?,
        maintenance::TickOutcome::Ran { .. }
    ));
    let repaired = w.head().await?;
    let current_graph = graph::cached_graph(w.project, repaired, w.storage.identity())
        .expect("publication warms the new index before the first reader arrives");
    let old = w.agent(&w.a, "knowledge.get", json!({"id":b})).await?;
    assert_eq!(old["document"]["standing"], "historical", "{old}");
    assert_eq!(old["document"]["successor"]["id"], json!(a));
    assert!(
        w.agent(&w.b, "knowledge.get", json!({"id":hidden}))
            .await
            .is_err()
    );
    let (_, hidden_bytes, _) =
        file_unchecked(&w.state, w.project, w.head().await?, hidden, &w.storage)
            .await?
            .expect("private file remains");
    assert_eq!(hidden_bytes, bytes);
    let hits = w
        .agent(
            &w.b,
            "knowledge.search",
            json!({"query":"quokka","types":["Lesson"]}),
        )
        .await?;
    assert_eq!(hits["results"].as_array().unwrap().len(), 1, "{hits}");
    let review: Uuid =
        sqlx::query_scalar("SELECT id FROM knowledge_maintenance_reviews WHERE project_id=$1 AND result_revision IS NOT NULL")
            .bind(w.project)
            .fetch_one(&w.state.pool)
            .await?;
    assert!(
        maintenance::undo(&w.state, w.org, w.project, w.b.actor_id, review)
            .await
            .is_err()
    );
    let read = app
        .clone()
        .oneshot(http("GET", &path, String::new()))
        .await?;
    let metrics: Value = serde_json::from_slice(&to_bytes(read.into_body(), 1024 * 1024).await?)?;
    // The missed comparison, its submitted recheck and the separate consolidation.
    assert_eq!(metrics["compared"], 3, "{metrics}");
    assert_eq!(metrics["modelCalls"], 0);
    assert_eq!(metrics["repairs"][0]["id"], json!(review));
    assert!(Arc::ptr_eq(
        &prior_graph.nodes[&hidden],
        &current_graph.nodes[&hidden]
    ));
    assert!(!Arc::ptr_eq(
        &prior_graph.nodes[&b],
        &current_graph.nodes[&b]
    ));
    assert_eq!(metrics["repairs"][0]["resultRevision"], json!(repaired));
    let document = app
        .clone()
        .oneshot(http(
            "GET",
            &format!("/api/v1/projects/{}/knowledge/documents/{b}", w.project),
            String::new(),
        ))
        .await?;
    assert!(document.status().is_success());
    let document: Value =
        serde_json::from_slice(&to_bytes(document.into_body(), 1024 * 1024).await?)?;
    let history = document["history"].as_array().unwrap();
    assert!(
        history
            .iter()
            .any(|v| v["revision"] == json!(repaired) && v["maintenance"] == true)
    );
    assert!(history.iter().any(|v| v.get("maintenance").is_none()));
    let permission = app
        .clone()
        .oneshot(http(
            "PUT",
            &format!("{path}?permissionOnly=true"),
            json!({"enabled": true, "comparisons": 12}).to_string(),
        ))
        .await?;
    assert!(permission.status().is_success());
    let permission: Value = serde_json::from_slice(&to_bytes(permission.into_body(), 8192).await?)?;
    assert_eq!(permission["comparisons"], 1);
    assert!(permission.get("repairs").is_none());
    for (document, revision, expected) in [(b, repaired, 1), (hidden, repaired, 0), (b, base, 0)] {
        let response = app
            .clone()
            .oneshot(http(
                "GET",
                &format!("{path}?document={document}&revision={revision}"),
                String::new(),
            ))
            .await?;
        assert!(response.status().is_success());
        let details: Value = serde_json::from_slice(&to_bytes(response.into_body(), 8192).await?)?;
        assert_eq!(details["repairs"].as_array().unwrap().len(), expected);
    }
    let reverted = app
        .clone()
        .oneshot(http(
            "POST",
            &format!("{path}/{review}/undo"),
            String::new(),
        ))
        .await?;
    assert!(reverted.status().is_success());
    let undo: Value = serde_json::from_slice(&to_bytes(reverted.into_body(), 1024 * 1024).await?)?;
    let retry = maintenance::undo(&w.state, w.org, w.project, w.owner, review).await?;
    assert_eq!(undo["revision"], retry["revision"]);
    let original = w.agent(&w.a, "knowledge.get", json!({"id":b})).await?;
    assert_eq!(original["document"]["content"], bytes);

    // Post-run cooldown refuses immediate manual re-triggers.
    let run_path = format!("{path}/run");
    let cooled = app
        .clone()
        .oneshot(http("POST", &run_path, String::new()))
        .await?;
    assert_eq!(cooled.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);

    // Clear cooldown, then fire 6 concurrent run-now calls: DB partial unique index ensures
    // exactly one run is created and every caller receives the same active run record.
    sqlx::query(
        "UPDATE knowledge_maintenance_runs SET finished_at = now() - interval '10 minutes' WHERE project_id = $1",
    )
    .bind(w.project)
    .execute(&w.state.pool)
    .await?;
    let concurrent = futures::future::join_all((0..6).map(|_| {
        let app = app.clone();
        let req = http("POST", &run_path, String::new());
        async move {
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let body: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            (status, body)
        }
    }))
    .await;
    let first_id = concurrent[0].1["run"]["id"].clone();
    let mut created_count = 0;
    let mut already_active_count = 0;
    for (status, body) in &concurrent {
        assert!(status.is_success(), "{body}");
        assert_eq!(body["run"]["id"], first_id, "{body}");
        assert_eq!(body["run"]["state"], "queued", "{body}");
        assert!(body["run"]["startedAt"].is_string(), "{body}");
        if body["alreadyActive"] == false {
            created_count += 1;
        } else {
            already_active_count += 1;
        }
    }
    assert_eq!(created_count, 1, "exactly one run-now creates a run");
    assert_eq!(
        already_active_count, 5,
        "all other concurrent calls see the active run"
    );
    let active_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_maintenance_runs WHERE project_id = $1 AND state IN ('queued', 'running')",
    )
    .bind(w.project)
    .fetch_one(&w.state.pool)
    .await?;
    assert_eq!(active_rows, 1);

    // A saturated live pool makes dreaming back off; releasing it lets the queued manual run execute immediately.
    let db_url = std::env::var("TEST_DATABASE_URL")?;
    let live_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&db_url)
        .await?;
    let mut held_conn = live_pool.acquire().await?;
    let backed = maintenance::run_due(&w.state, Some(&live_pool), review_fixture).await?;
    assert!(matches!(
        backed,
        maintenance::TickOutcome::BackedOff {
            reason: "live_pool_saturated",
            ..
        }
    ));
    held_conn.return_to_pool().await;
    let ran = maintenance::run_due(&w.state, Some(&live_pool), review_fixture).await?;
    match ran {
        maintenance::TickOutcome::Ran {
            project,
            run_id,
            trigger,
            ..
        } => {
            assert_eq!(project, w.project);
            assert_eq!(json!(run_id), first_id);
            assert_eq!(trigger, "manual");
        }
        other => panic!("expected manual run after live pool cleared, got {other:?}"),
    }
    let after = app
        .oneshot(http(
            "GET",
            &format!("{path}?permissionOnly=true"),
            String::new(),
        ))
        .await?;
    assert!(after.status().is_success());
    let after_json: Value =
        serde_json::from_slice(&to_bytes(after.into_body(), 1024 * 1024).await?)?;
    assert!(after_json["activeRun"].is_null(), "{after_json}");
    assert!(after_json["cooldownUntil"].is_string(), "{after_json}");
    live_pool.close().await;

    println!(
        "MAINTENANCE_PROOF compared={} repaired={} model_calls={} search_hits={} undo_replayed={}",
        metrics["compared"],
        metrics["repaired"],
        metrics["modelCalls"],
        hits["results"].as_array().unwrap().len(),
        retry["replayed"]
    );
    Ok(())
}

// A long review remains active while steps arrive. Losing the summary
// cannot invalidate the publication or hide late model responses.
async fn review_progress(w: &World, conversation: Uuid) -> anyhow::Result<()> {
    let db = &w.state.pool;
    let run = Uuid::new_v4();
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'review')")
        .bind(conversation).execute(db).await?;
    sqlx::query("INSERT INTO knowledge_maintenance_runs(id,project_id,trigger,state,conversation_id,started_at)
        VALUES($1,$2,'manual','running',$3,now()-interval '1 hour')")
        .bind(run).bind(w.project).bind(conversation).execute(db).await?;
    let answer = "INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at)
        VALUES($1,1,$2,jsonb_build_object('type','step.completed'),now()-interval '11 minutes')";
    sqlx::query(answer)
        .bind(conversation)
        .bind(0_i64)
        .execute(db)
        .await?;
    let active = maintenance::active_and_cooldown(&w.state, w.project)
        .await?
        .0;
    assert_eq!(active.unwrap().id, run);

    sqlx::query("UPDATE knowledge_maintenance_runs SET submitted_at=started_at WHERE id=$1")
        .bind(run)
        .execute(db)
        .await?;
    sqlx::query("UPDATE conversation_events SET recorded_at=now()-interval '46 minutes' WHERE conversation_id=$1")
        .bind(conversation).execute(db).await?;
    assert!(
        maintenance::active_and_cooldown(&w.state, w.project)
            .await?
            .0
            .is_none()
    );
    sqlx::query(answer)
        .bind(conversation)
        .bind(1_i64)
        .execute(db)
        .await?;
    for _ in 0..2 {
        let mut tx = db.begin().await?;
        maintenance::record_answers(&mut tx, conversation).await?;
        tx.commit().await?;
    }
    let (status, warning, calls, total): (String, String, i64, i64) = sqlx::query_as(
        "SELECT r.state,r.error,r.model_calls,g.model_calls FROM knowledge_maintenance_runs r
        JOIN knowledge_maintenance_projects g USING(project_id) WHERE r.id=$1",
    )
    .bind(run)
    .fetch_one(db)
    .await?;
    assert_eq!(status, "completed");
    assert!(warning.contains("final summary"), "{warning}");
    assert_eq!((calls, total), (2, 2));

    let idle = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO knowledge_maintenance_runs(id,project_id,trigger,state,started_at)
        VALUES($1,$2,'manual','running',now()-interval '1 hour')",
    )
    .bind(idle)
    .bind(w.project)
    .execute(db)
    .await?;
    assert!(
        maintenance::active_and_cooldown(&w.state, w.project)
            .await?
            .0
            .is_none()
    );
    let error: String = sqlx::query_scalar(
        "SELECT error FROM knowledge_maintenance_runs WHERE id=$1 AND state='failed'",
    )
    .bind(idle)
    .fetch_one(db)
    .await?;
    assert!(
        error.contains("45 minutes") && error.contains("workspace"),
        "{error}"
    );
    Ok(())
}

async fn native_decision(
    w: &World,
    owner: &crate::intelligence::ExecutionContext,
    member: &crate::intelligence::ExecutionContext,
) -> anyhow::Result<()> {
    let old = Uuid::new_v4();
    let replacement = Uuid::new_v4();
    w.publish(&w.a, "native-old", vec![json!({"id":old,"path":"decisions/native-old.md","content":okf("decision","Old native standard","  status: proposed\n","Original integration.")})]).await?;
    w.decide("native-old-accept", old, w.head().await?, "accept")
        .await?;
    w.publish(&w.a, "native-new", vec![json!({"id":replacement,"path":"decisions/native-new.md","content":okf("decision","New native standard",&format!("  status: proposed\n  supersedes: {old}\n"),"The member explicitly chose this replacement.")})]).await?;
    let revision = w.head().await?;
    let args = json!({"operationId":"native-standard","id":replacement,"revision":revision,"action":"accept","rationale":"Member explicitly selected the replacement in this conversation."});
    assert!(matches!(
        execute_native(&w.state, member, "knowledge.decide", &args).await,
        Err(AppError::Forbidden)
    ));
    let mut stale_context = owner.clone();
    stale_context.policy_revision -= 1;
    assert!(matches!(
        execute_native(&w.state, &stale_context, "knowledge.decide", &args).await,
        Err(AppError::Conflict(_))
    ));
    let mut no_conversation = owner.clone();
    no_conversation.conversation_id = None;
    assert!(matches!(
        execute_native(&w.state, &no_conversation, "knowledge.decide", &args).await,
        Err(AppError::Forbidden)
    ));
    let mut invalid_grant = owner.clone();
    invalid_grant.external_grant_id = Some(Uuid::new_v4());
    assert!(
        execute_native(&w.state, &invalid_grant, "knowledge.decide", &args)
            .await
            .is_err()
    );
    let mut outsider = owner.clone();
    outsider.audience.push(Uuid::new_v4());
    assert!(
        execute_native(&w.state, &outsider, "knowledge.decide", &args)
            .await
            .is_err()
    );
    let accepted = execute_native(&w.state, owner, "knowledge.decide", &args).await?;
    assert_eq!(accepted["action"], "accept");
    assert_eq!(accepted["reviewedRevision"], json!(revision));
    assert_eq!(accepted["superseded"], json!([old]));
    let replay = execute_native(&w.state, owner, "knowledge.decide", &args).await?;
    assert_eq!(replay["revision"], accepted["revision"]);
    assert_eq!(replay["replayed"], true);
    // A decision on the text before it was accepted names who accepted it, and changes nothing.
    let mut stale = args.clone();
    stale["operationId"] = json!("native-stale");
    stale["action"] = json!("reject");
    match execute_native(&w.state, owner, "knowledge.decide", &stale).await {
        Err(AppError::ConflictWithRecovery { message, recovery }) => {
            assert!(
                message.contains("already accepted this document on"),
                "{message}"
            );
            assert!(message.ends_with("Nothing more is needed."), "{message}");
            assert!(recovery.contains("no decision is needed"), "{recovery}");
        }
        other => panic!("{other:?}"),
    }
    Ok(())
}

/// A Tessera-shaped decision (its body opens with its title as an H1, and four documents are
/// constrained by it) reads back with who decided it, by name and never by actor id; a
/// proposal names who proposed it; and a superseded decision lists only its own decisions,
/// not the acceptance of the document that replaced it.
async fn provenance(w: &World) -> anyhow::Result<()> {
    let title = "Freeze ClickHouse events table DDL until the EU-Frankfurt cutover is signed off";
    let freeze = Uuid::new_v4();
    let mut files = vec![
        json!({"id":freeze,"path":"decisions/ingest-schema-freeze.md","content":okf("Decision",title,"  status: proposed\n  applies_to: [clickhouse-events-ddl, frankfurt-cutover]\n  rationale: One moving part at a time until Frankfurt is cut over.\n",&format!("# {title}\n\nOwner: Marcus Rodriguez, Platform + Ingest.\n\nNo DDL on the events table until Frankfurt signs off."))}),
    ];
    for (path, name) in [
        (
            "decisions/cohort-queries-read-replica.md",
            "Cohort builder and dashboard reads run on the analytics read replica",
        ),
        (
            "decisions/billing-meter-own-table.md",
            "Billing meter counts events in its own table",
        ),
        (
            "decisions/otlp-maps-to-existing-fields.md",
            "OTLP maps into existing event fields",
        ),
        (
            "features/nl-cohort-builder.md",
            "Natural-language cohort builder",
        ),
    ] {
        files.push(json!({"id":Uuid::new_v4(),"path":path,"content":okf("Feature",name,"  links:\n    - rel: constrained_by\n      target: ../decisions/ingest-schema-freeze.md\n","Works around the freeze.")}));
    }
    w.publish(&w.a, "tessera-freeze", files).await?;
    w.decide("tessera-accept-freeze", freeze, w.head().await?, "accept")
        .await?;
    let listed = w
        .agent(
            &w.b,
            "knowledge.list",
            json!({"types":["decision"],"limit":500}),
        )
        .await?;
    let row = listed["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == json!(freeze))
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(
        row["snippet"],
        "Owner: Marcus Rodriguez, Platform + Ingest."
    );
    let read = w.agent(&w.b, "knowledge.get", json!({"id":freeze})).await?;
    assert_eq!(
        read["links"]["backlinks"].as_array().unwrap().len(),
        4,
        "{read}"
    );
    assert_eq!(read["receipts"].as_array().unwrap().len(), 1, "{read}");
    let receipt = &read["receipts"][0];
    assert_eq!(receipt["action"], "accept");
    assert_eq!(receipt["actor"], "Person A");
    assert_eq!(receipt["channel"], acceptance::Channel::Studio.as_str());
    assert_eq!(receipt["rationale"], "accept after review");
    assert!(receipt["at"].is_string(), "{receipt}");
    assert!(receipt.get("actorId").is_none(), "{receipt}");
    let provenance = json!([&read["receipts"], &read["proposedBy"]]).to_string();
    assert!(
        !provenance.contains(&w.owner.to_string()),
        "no actor id in who decided: {read}"
    );
    assert!(
        read["proposedBy"].is_null(),
        "a decided record has no proposer: {read}"
    );

    // Person A's agent proposes a flat cap, which A accepts; B's agent proposes its
    // replacement, which names B as its proposer and has no receipt until A accepts it.
    let flat = Uuid::new_v4();
    w.publish(&w.a, "tessera-flat", vec![json!({"id":flat,"path":"decisions/anomaly-explainer-cost-ceiling.md","content":okf("Decision","Flat $400 cap on explainer spend per customer","  status: proposed\n  applies_to: [anomaly-detection]\n","# Flat $400 cap on explainer spend per customer\n\nEach customer's explainer spend stops at $400 a month.")})]).await?;
    w.decide("tessera-accept-flat", flat, w.head().await?, "accept")
        .await?;
    let tiered = Uuid::new_v4();
    w.publish(&w.b, "tessera-tiered", vec![json!({"id":tiered,"path":"decisions/anomaly-explainer-cost-ceiling-by-tier.md","content":okf("Decision","Per-tier cap on explainer spend",&format!("  status: proposed\n  supersedes: {flat}\n  applies_to: [anomaly-detection, billing-meter]\n"),"# Per-tier cap on explainer spend\n\nReplaces the flat $400 per customer ceiling.")})]).await?;
    let proposal = w.agent(&w.a, "knowledge.get", json!({"id":tiered})).await?;
    assert_eq!(proposal["document"]["standing"], "proposed");
    assert_eq!(proposal["proposedBy"]["actor"], "Person B", "{proposal}");
    assert!(proposal["proposedBy"]["at"].is_string(), "{proposal}");
    // The proposer's id is how a subscription tells its own proposals; receipts stay name-only.
    assert_eq!(
        proposal["proposedBy"]["actorId"],
        json!(w.b.actor_id),
        "{proposal}"
    );
    assert_eq!(proposal["receipts"], json!([]));
    // A list that asks for proposals names each one's own proposer, from one history read.
    let review = Uuid::new_v4();
    w.publish(&w.a, "tessera-review", vec![json!({"id":review,"path":"decisions/explainer-cost-review.md","content":okf("Decision","Review explainer spend monthly","  status: proposed\n","# Review explainer spend monthly")})]).await?;
    let listed = w
        .agent(
            &w.a,
            "knowledge.list",
            json!({"types":["decision"],"proposed":"any"}),
        )
        .await?;
    let rows = listed["documents"].as_array().unwrap();
    let row = |id: Uuid| {
        rows.iter()
            .find(|d| d["id"] == json!(id))
            .unwrap_or_else(|| panic!("{listed}"))
    };
    for (id, actor, actor_id) in [
        (tiered, "Person B", w.b.actor_id),
        (review, "Person A", w.a.actor_id),
    ] {
        let proposer = &row(id)["proposedBy"];
        assert_eq!(proposer["actor"], actor, "{listed}");
        assert!(proposer["at"].is_string(), "{listed}");
        assert_eq!(proposer["actorId"], json!(actor_id), "{listed}");
    }
    assert!(
        row(flat).get("proposedBy").is_none(),
        "a decided row names no proposer: {listed}"
    );
    let unasked = w
        .agent(&w.a, "knowledge.list", json!({"types":["decision"]}))
        .await?;
    assert!(
        unasked["documents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d.get("proposedBy").is_none()),
        "a list that doesn't ask for proposals reads no history: {unasked}"
    );
    w.decide("tessera-accept-tiered", tiered, w.head().await?, "accept")
        .await?;
    let superseded = w.agent(&w.b, "knowledge.get", json!({"id":flat})).await?;
    assert_eq!(
        superseded["document"]["status"], "superseded",
        "{superseded}"
    );
    assert_eq!(
        superseded["receipts"].as_array().unwrap().len(),
        1,
        "only the flat cap's own acceptance: {superseded}"
    );
    let ledger = acceptance::receipts(&w.state, w.project, flat).await?;
    assert_eq!(
        ledger.as_array().unwrap().len(),
        2,
        "Studio's page keeps the replacement: {ledger}"
    );
    Ok(())
}

fn amend_args(key: &str, id: Uuid, revision: Uuid, new: &str) -> Value {
    let amendment = json!({"rationale":"The cooldown is longer.","edits":[{"old":"Wait 5 minutes.","new":new},{"section":"## Retry","new":"## Retry\n\nRetry three times."}]});
    json!({"operationId":key,"id":id,"revision":revision,"amendment":amendment.to_string()})
}

/// Targeted edits with no Chief turn: a member who cannot decide gives an accepted decision a
/// pending version that revises it, proposed by the member, with its deciders; accepting it
/// writes it into the same document. Someone who may decide fixes the accepted text in place.
/// A stale revision or a missing text changes nothing; a retry after head moved returns the
/// first result; a proposal is amended in place. Returns the accepted decision.
async fn amendments(w: &World) -> anyhow::Result<Uuid> {
    let decider = w.owner;
    let body =
        "# Cooldown\n\n## Wait\n\nWait 5 minutes.\n\n## Retry\n\nRetry twice.\n\n## Other\n\nKeep.";
    let created = w.agent(&w.b, "knowledge.create", json!({"operationId":"amend-source","path":"decisions/cooldown.md","content":okf("decision","Cooldown",&format!("  status: proposed\n  applies_to: [retries]\n  deciders: ['{decider}']\n"),body)})).await?;
    let source: Uuid = serde_json::from_value(created["documentId"].clone())?;
    let proposed_at: Uuid = serde_json::from_value(created["revision"].clone())?;
    w.decide("amend-accept", source, proposed_at, "accept")
        .await?;
    let accepted_at = w.head().await?;

    let stale = w
        .agent(
            &w.b,
            "knowledge.amend",
            amend_args("amend-stale", source, proposed_at, "Wait 10 minutes."),
        )
        .await;
    assert!(matches!(stale, Err(AppError::Conflict(_))), "{stale:?}");
    let missing = json!({"operationId":"amend-missing","id":source,"revision":accepted_at,"amendment":json!({"rationale":"r","edits":[{"old":"Retry twice.","new":"x"},{"old":"Wait 6 minutes.","new":"y"}]}).to_string()});
    let missing = w.agent(&w.b, "knowledge.amend", missing).await;
    assert!(
        format!("{missing:?}").contains("Edit 2: the old text is not in the document"),
        "{missing:?}"
    );
    assert_eq!(
        w.head().await?,
        accepted_at,
        "a refused amendment published"
    );

    let args = amend_args("amend-1", source, accepted_at, "Wait 10 minutes.");
    let receipt = w.agent(&w.b, "knowledge.amend", args.clone()).await?;
    assert_eq!(receipt["revises"], json!(source), "{receipt}");
    let replacement: Uuid = serde_json::from_value(receipt["documentId"].clone())?;
    let read = w
        .agent(&w.a, "knowledge.get", json!({"id":replacement}))
        .await?;
    let document = &read["document"];
    assert_eq!(document["standing"], "proposed", "{read}");
    assert_eq!(document["title"], "Cooldown");
    assert_eq!(document["deciders"], json!([decider]));
    // The reason is the pending version's change note; the rationale stays the document's own.
    assert!(document["rationale"].is_null(), "{read}");
    let content = document["content"].as_str().unwrap();
    assert_eq!(
        okf::change_note(content).as_deref(),
        Some("The cooldown is longer."),
        "{content}"
    );
    assert!(
        content.contains("Wait 10 minutes.")
            && content.contains("Retry three times.")
            && content.contains("Keep."),
        "{content}"
    );
    assert_eq!(read["proposedBy"]["actorId"], json!(w.b.actor_id), "{read}");
    assert_eq!(read["links"]["outgoing"][0]["rel"], "revises", "{read}");
    assert_eq!(
        read["links"]["outgoing"][0]["document"]["id"],
        json!(source)
    );
    let old = w.agent(&w.a, "knowledge.get", json!({"id":source})).await?;
    assert_eq!(
        old["document"]["standing"], "accepted",
        "the source stays guidance until a person accepts"
    );

    // Head moves; a retry with the same key and body still returns the first result.
    w.publish(&w.a, "amend-unrelated", vec![json!({"id":Uuid::new_v4(),"path":"notes/amend-unrelated.md","content":"---\ntype: note\n---\nX"})]).await?;
    assert_eq!(w.agent(&w.b, "knowledge.amend", args).await?, receipt);

    // Accepting the pending version writes it into the source: same id, new version.
    let swap = w
        .decide(
            "amend-accept-replacement",
            replacement,
            w.head().await?,
            "accept",
        )
        .await?;
    assert_eq!(swap["superseded"], json!([source]), "{swap}");
    let now = w.agent(&w.a, "knowledge.get", json!({"id":source})).await?;
    assert_eq!(now["document"]["standing"], "accepted", "{now}");
    let text = now["document"]["content"].as_str().unwrap();
    assert!(
        text.contains("Wait 10 minutes.") && !text.contains("revises"),
        "{text}"
    );
    let pending = w
        .agent(&w.a, "knowledge.get", json!({"id":replacement}))
        .await?;
    assert_eq!(pending["document"]["standing"], "historical", "{pending}");

    // Someone who may decide fixes the wording of accepted text in place; it stays accepted.
    let fix = json!({"operationId":"amend-owner","id":source,"revision":w.head().await?,"amendment":json!({"rationale":"Typo.","edits":[{"old":"Keep.","new":"Keep it."}]}).to_string()});
    let fixed = w.agent(&w.a, "knowledge.amend", fix).await?;
    assert_eq!(fixed["documentId"], json!(source), "{fixed}");
    let now = w.agent(&w.a, "knowledge.get", json!({"id":source})).await?;
    assert_eq!(now["document"]["standing"], "accepted", "{now}");
    assert!(
        now["document"]["content"]
            .as_str()
            .unwrap()
            .contains("Keep it.")
    );

    // A title fix by someone who may decide applies in place too, with no edits to the body.
    let retitle = json!({"operationId":"amend-title","id":source,"revision":w.head().await?,"amendment":json!({"rationale":"The title says 10 minutes.","title":"Cooldown of 10 minutes"}).to_string()});
    let retitled = w.agent(&w.a, "knowledge.amend", retitle).await?;
    assert_eq!(retitled["documentId"], json!(source), "{retitled}");
    let now = w.agent(&w.a, "knowledge.get", json!({"id":source})).await?;
    assert_eq!(now["document"]["standing"], "accepted", "{now}");
    assert_eq!(now["document"]["title"], "Cooldown of 10 minutes", "{now}");
    let content = now["document"]["content"].as_str().unwrap();
    assert!(content.contains("# Cooldown of 10 minutes\n"), "{content}");
    assert_eq!(
        okf::change_note(content).as_deref(),
        Some("The title says 10 minutes.")
    );

    // A revision that changes only the title is the same fix: in place, no pending version.
    let read = w.agent(&w.a, "knowledge.get", json!({"id":source})).await?;
    let text = read["document"]["content"].as_str().unwrap().replace(
        "title: Cooldown of 10 minutes",
        "title: Cooldown, 10 minutes",
    );
    let revised = w.agent(&w.a, "knowledge.revise", json!({"operationId":"revise-title","id":source,"revision":w.head().await?,"content":text,"reason":"Shorter title."})).await?;
    assert_eq!(revised["documentId"], json!(source), "{revised}");
    assert!(revised.get("revises").is_none(), "{revised}");
    let now = w.agent(&w.a, "knowledge.get", json!({"id":source})).await?;
    assert_eq!(now["document"]["title"], "Cooldown, 10 minutes", "{now}");
    assert_eq!(now["document"]["standing"], "accepted", "{now}");
    assert_eq!(
        okf::change_note(now["document"]["content"].as_str().unwrap()).as_deref(),
        Some("Shorter title.")
    );

    // A proposal is amended in place and stays proposed.
    let proposal = w.agent(&w.b, "knowledge.create", json!({"operationId":"amend-proposal","path":"decisions/cooldown-draft.md","content":okf("decision","Draft","  status: proposed\n  rationale: First.\n",body)})).await?;
    let id: Uuid = serde_json::from_value(proposal["documentId"].clone())?;
    let in_place = w
        .agent(
            &w.b,
            "knowledge.amend",
            amend_args("amend-in-place", id, w.head().await?, "Wait 10 minutes."),
        )
        .await?;
    assert_eq!(in_place["documentId"], json!(id));
    assert!(in_place.get("supersedes").is_none(), "{in_place}");
    let read = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
    assert_eq!(read["document"]["standing"], "proposed");
    assert_eq!(read["document"]["rationale"], "First.");
    assert_eq!(
        okf::change_note(read["document"]["content"].as_str().unwrap()).as_deref(),
        Some("The cooldown is longer.")
    );
    Ok(source)
}

/// Revising keeps one document: anyone who may edit revises another's proposal, a rejected
/// one reopens as a proposal with its rejection kept, and an accepted one gets a pending
/// version while its text stays current.
async fn revisions(w: &World) -> anyhow::Result<()> {
    let text = |content: &Value| content["document"]["content"].as_str().unwrap().to_owned();
    let made = w.agent(&w.a, "knowledge.create", json!({"operationId":"revise-make","path":"decisions/revise.md","content":okf("decision","Revise","  status: proposed\n","First text.")})).await?;
    let id: Uuid = serde_json::from_value(made["documentId"].clone())?;
    // The proposal is on a thread, so each revision shows there.
    let thread = Uuid::new_v4();
    let mut tx = w.state.pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(thread).bind(w.org).bind(w.project).bind(w.owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Revise','Contract')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    super::artifacts::link_in_transaction(
        &w.state, &mut tx, w.owner, w.org, thread, id, "document",
    )
    .await?;
    tx.commit().await?;
    let revise = |key: &str, id: Uuid, revision: Uuid, status: &str, body: &str| json!({"operationId":key,"id":id,"revision":revision,"content":okf("decision","Revise",&format!("  status: {status}\n"),body)});
    // B revises A's proposal; it stays a proposal under the same id.
    let by_b = w
        .agent(
            &w.b,
            "knowledge.revise",
            revise("revise-b", id, w.head().await?, "proposed", "Second text."),
        )
        .await?;
    assert_eq!(by_b["documentId"], json!(id), "{by_b}");
    let read = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
    assert_eq!(read["document"]["standing"], "proposed");
    assert!(text(&read).contains("Second text."));
    // A, who wrote the text B changed, is addressed; B, who made the revision, is not.
    let addressed: Vec<Uuid> = sqlx::query_scalar("SELECT addressed FROM thread_activity WHERE thread_id=$1 AND kind='revision' AND subject_id=$2")
        .bind(thread)
        .bind(id.to_string())
        .fetch_one(&w.state.pool)
        .await?;
    assert_eq!(addressed, vec![w.a.actor_id]);

    // Rejected, then revised: it reopens as a proposal and keeps the rejection.
    w.decide("revise-reject", id, w.head().await?, "reject")
        .await?;
    // Deciding a proposal on a thread makes the decider one of its people, and a follower.
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2",
    )
    .bind(thread)
    .bind(w.owner)
    .fetch_optional(&w.state.pool)
    .await?;
    assert_eq!(role.as_deref(), Some("member"));
    let mut conn = w.state.pool.acquire().await?;
    let followers = crate::thread_conversation::followers(&mut conn, thread).await?;
    assert!(followers.contains(&w.owner), "{followers:?}");
    drop(conn);
    let reopened = w
        .agent(
            &w.b,
            "knowledge.revise",
            revise(
                "revise-reopen",
                id,
                w.head().await?,
                "rejected",
                "Third text.",
            ),
        )
        .await?;
    assert_eq!(reopened["documentId"], json!(id), "{reopened}");
    let read = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
    assert_eq!(read["document"]["standing"], "proposed", "{read}");
    assert!(!text(&read).contains("decided_by"), "{read}");
    assert_eq!(read["receipts"][0]["action"], "reject", "{read}");

    // Accepted, then revised: a pending version; the accepted text stays current.
    w.decide("revise-accept", id, w.head().await?, "accept")
        .await?;
    let pending = w
        .agent(
            &w.b,
            "knowledge.revise",
            revise(
                "revise-pending",
                id,
                w.head().await?,
                "accepted",
                "Fourth text.",
            ),
        )
        .await?;
    assert_eq!(pending["revises"], json!(id), "{pending}");
    assert_ne!(pending["documentId"], json!(id));
    let read = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
    assert_eq!(read["document"]["standing"], "accepted");
    assert!(text(&read).contains("Third text."), "{read}");
    let draft = w
        .agent(&w.a, "knowledge.get", json!({"id":pending["documentId"]}))
        .await?;
    assert_eq!(draft["document"]["standing"], "proposed", "{draft}");

    // Only a real edit to the pending version is a revision line: one A makes elsewhere in the
    // project adds none, and B's next edit is one line, compared with B's own previous text.
    let lines = || async {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT actor_id,data FROM thread_activity WHERE thread_id=$1 AND kind='revision' AND subject_id=$2 ORDER BY created_at,id")
            .bind(thread)
            .bind(id.to_string())
            .fetch_all(&w.state.pool)
            .await
    };
    let before = lines().await?.len();
    w.agent(&w.a, "knowledge.create", json!({"operationId":"revise-elsewhere","path":"notes/elsewhere.md","content":okf("note","Elsewhere","","Unrelated.")})).await?;
    assert_eq!(
        lines().await?.len(),
        before,
        "an unrelated publication adds no line"
    );
    let pending_id: Uuid = serde_json::from_value(pending["documentId"].clone())?;
    let again = w
        .agent(
            &w.b,
            "knowledge.revise",
            revise(
                "revise-pending-again",
                pending_id,
                w.head().await?,
                "proposed",
                "Fifth text.",
            ),
        )
        .await?;
    assert_eq!(again["documentId"], json!(pending_id), "{again}");
    let draft = w
        .agent(&w.a, "knowledge.get", json!({"id":pending_id}))
        .await?;
    assert!(text(&draft).contains(&format!("revises: {id}")), "{draft}");
    let lines = lines().await?;
    assert_eq!(lines.len(), before + 1, "{lines:?}");
    let (actor, data) = lines.last().unwrap();
    assert_eq!(*actor, w.b.actor_id);
    assert_eq!(data["documentId"], json!(pending_id));
    assert_eq!(data["previousDocumentId"], json!(pending_id));
    assert_eq!(
        (data["linesAdded"].as_i64(), data["linesRemoved"].as_i64()),
        (Some(1), Some(1)),
        "{data}"
    );

    // A wording fix applied in place to the accepted document is a line too, quoting its reason.
    let fix = json!({"operationId":"revise-wording","id":id,"revision":w.head().await?,"amendment":json!({"rationale":"Third is spelled out.","edits":[{"old":"Third text.","new":"The third text."}]}).to_string()});
    w.agent(&w.a, "knowledge.amend", fix).await?;
    let (body, data): (Option<String>, Value) = sqlx::query_as("SELECT body,data FROM thread_activity WHERE thread_id=$1 AND kind='revision' AND subject_id=$2 ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(thread)
        .bind(id.to_string())
        .fetch_one(&w.state.pool)
        .await?;
    assert_eq!(body.as_deref(), Some("Third is spelled out."), "{data}");
    assert_eq!(data["amended"], true, "{data}");

    // An agent's file edit of accepted guidance (Chief's checkpoint) becomes its pending version:
    // the accepted text stays, and no copy supersedes it.
    let current = text(&w.agent(&w.a, "knowledge.get", json!({"id":id})).await?);
    let edited = current.replace("The third text.", "The sixth text.");
    let published = w
        .publish(
            &w.a,
            "revise-by-file",
            vec![json!({"id":id,"path":"decisions/revise.md","content":edited})],
        )
        .await?;
    let read = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
    assert_eq!(read["document"]["standing"], "accepted", "{read}");
    assert!(text(&read).contains("The third text."), "{read}");
    let pending_edit = read["links"]["backlinks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| {
            l["rel"] == "revises"
                && l["document"]["standing"] == "proposed"
                && l["document"]["id"] != json!(pending_id)
        })
        .unwrap_or_else(|| panic!("no pending version from the file edit: {read} {published}"));
    let edit = w
        .agent(
            &w.a,
            "knowledge.get",
            json!({"id":pending_edit["document"]["id"]}),
        )
        .await?;
    assert!(text(&edit).contains("The sixth text."), "{edit}");
    Ok(())
}

/// An agent's publication can't carry what only a decision writes, on either agent path:
/// the keys are dropped, the proposal stays a proposal, and a retry still finds its document.
async fn agents_cannot_plant_a_decision(w: &World) -> anyhow::Result<()> {
    let planted = "  status: proposed\n  decided_via: mcp-app\n  decided_by: forged\n  decision_note: forged\n";
    let published = Uuid::new_v4();
    w.publish(&w.a, "plant-publish", vec![json!({"id":published,"path":"decisions/planted.md","content":okf("Decision","Planted by publish",planted,"x")})]).await?;
    let create = json!({"operationId":"plant-create","path":"decisions/planted-create.md","content":okf("Decision","Planted by create",planted,"y")});
    let created = w.agent(&w.a, "knowledge.create", create.clone()).await?;
    let retried = w.agent(&w.a, "knowledge.create", create).await?;
    assert_eq!(retried, created, "a retry finds its own document");
    for id in [json!(published), created["documentId"].clone()] {
        let read = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
        assert_eq!(read["document"]["standing"], "proposed", "{read}");
        let content = read["document"]["content"].as_str().unwrap();
        assert!(
            !content.contains("decided_") && !content.contains("decision_note"),
            "{content}"
        );
    }
    Ok(())
}

async fn human_creation(w: &World) -> anyhow::Result<()> {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (_, before) = w.files().await?;
    let id = Uuid::new_v4();
    let request = json!({"operationId":"human-create","id":id,"title":"Imported reference","content":"---\ntype: Reference\ncustom: keep\n---\n# Notes\nHuman-authored knowledge."});
    let create = |body: Value| {
        let input = serde_json::from_value(body).unwrap();
        studio::create_with_storage(&w.state, w.owner, w.project, input, &w.storage)
    };
    let token = "k".repeat(43);
    let csrf = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,$4,'smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(w.owner).bind(digest(token.as_bytes())).bind(&csrf).execute(&w.state.pool).await?;
    let cookie = format!(
        "studio-session-{}={token}",
        &digest(b"http://localhost")[..12]
    );
    let route = format!("/api/v1/projects/{}/knowledge/documents", w.project);
    let app = studio::router().with_state(w.state.clone());
    let http_request = |cookie: &str, csrf: &str| {
        Request::builder()
            .method("POST")
            .uri(&route)
            .header("content-type", "application/json")
            .header("origin", "http://localhost")
            .header("cookie", cookie)
            .header("x-studio-csrf", csrf)
            .body(Body::from(request.to_string()))
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(http_request("", &csrf)).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.clone()
            .oneshot(http_request(&cookie, "wrong"))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = app.oneshot(http_request(&cookie, &csrf)).await?;
    let status = response.status();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["id"], json!(id));
    let (_, after) = w.files().await?;
    assert_eq!(after.len(), before.len() + 1);
    for file in &before {
        assert!(
            after.contains(file),
            "human creation modified an existing file"
        );
    }
    let reference = w.agent(&w.a, "knowledge.get", json!({"id":id})).await?;
    assert_eq!(reference["document"]["standing"], "reference");
    let second = json!({"operationId":"human-next","id":Uuid::new_v4(),"title":"Another reference","content":"Second document"});
    create(second).await?;
    let head_after = w.head().await?;
    assert_eq!(create(request.clone()).await?, result);
    assert_eq!(w.head().await?, head_after, "retry created a new revision");
    let mut changed = request.clone();
    changed["content"] = json!("Changed content");
    assert!(matches!(create(changed).await, Err(AppError::Conflict(_))));
    let denied = studio::create_with_storage(
        &w.state,
        w.b.actor_id,
        w.project,
        serde_json::from_value(request).unwrap(),
        &w.storage,
    )
    .await;
    assert!(
        matches!(denied, Err(AppError::Forbidden)),
        "revoked member created knowledge: {denied:?}"
    );
    human_editing(w, id, &cookie, &csrf).await?;
    Ok(())
}

async fn human_editing(w: &World, id: Uuid, cookie: &str, csrf: &str) -> anyhow::Result<()> {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let (expected, before) = w.files().await?;
    let body = json!({"operationId":"human-edit","expectedRevision":expected,"title":"Edited title","content":"Edited **body**."});
    let path = format!("/api/v1/projects/{}/knowledge/documents/{id}", w.project);
    let request = |cookie: &str, csrf: &str| {
        Request::builder()
            .method("PATCH")
            .uri(&path)
            .header("content-type", "application/json")
            .header("origin", "http://localhost")
            .header("cookie", cookie)
            .header("x-studio-csrf", csrf)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let app = studio::router().with_state(w.state.clone());
    assert_eq!(
        app.clone().oneshot(request("", csrf)).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.clone()
            .oneshot(request(cookie, "wrong"))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = app.clone().oneshot(request(cookie, csrf)).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let saved: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    let (_, after) = w.files().await?;
    for old in before.iter().filter(|file| file["id"] != json!(id)) {
        assert!(after.contains(old), "editing changed an unrelated document");
    }
    let changed = after.iter().find(|file| file["id"] == json!(id)).unwrap();
    let content = changed["content"].as_str().unwrap();
    assert!(content.contains("custom: keep"));
    let concept = okf::parse(content).unwrap();
    assert_eq!(concept.title, "Edited title");
    assert_eq!(concept.body, "Edited **body**.");
    assert_eq!(concept.status, None);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&path)
                .header("cookie", cookie)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let view: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(view["canEdit"], true);
    assert!(
        view["contributors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|person| person["id"] == json!(w.owner))
    );

    // Another publication does not change the meaning of replaying this edit.
    studio::create_with_storage(&w.state, w.owner, w.project,
        serde_json::from_value(json!({"operationId":"after-edit","id":Uuid::new_v4(),"title":"Later","content":"Later content"}))?, &w.storage).await?;
    let later_head = w.head().await?;
    let replay = studio::update_with_storage(
        &w.state,
        w.owner,
        w.project,
        id,
        serde_json::from_value(body.clone())?,
        &w.storage,
    )
    .await?;
    assert_eq!(replay, saved);
    assert_eq!(w.head().await?, later_head);
    let mut stale = body.clone();
    stale["operationId"] = json!("stale-edit");
    assert!(matches!(
        studio::update_with_storage(
            &w.state,
            w.owner,
            w.project,
            id,
            serde_json::from_value(stale)?,
            &w.storage
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let mut conflict = body.clone();
    conflict["content"] = json!("Different payload");
    assert!(matches!(
        studio::update_with_storage(
            &w.state,
            w.owner,
            w.project,
            id,
            serde_json::from_value(conflict)?,
            &w.storage
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        studio::update_with_storage(
            &w.state,
            w.b.actor_id,
            w.project,
            id,
            serde_json::from_value(body.clone())?,
            &w.storage
        )
        .await,
        Err(AppError::Forbidden)
    ));

    w.decide("accept-edited-reference", id, later_head, "accept")
        .await?;
    let accepted_head = w.head().await?;
    let blocked = json!({"operationId":"edit-accepted","expectedRevision":accepted_head,"title":"Blocked","content":"Cannot rewrite an accepted record."});
    assert!(matches!(
        studio::update_with_storage(
            &w.state,
            w.owner,
            w.project,
            id,
            serde_json::from_value(blocked)?,
            &w.storage
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let response = app
        .oneshot(
            Request::builder()
                .uri(&path)
                .header("cookie", cookie)
                .body(Body::empty())?,
        )
        .await?;
    let view: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(view["canEdit"], false);
    Ok(())
}

async fn linked_document_permissions(
    w: &World,
    owner_context: &crate::intelligence::ExecutionContext,
    member_context: &crate::intelligence::ExecutionContext,
) -> anyhow::Result<()> {
    let secret = Uuid::new_v4();
    let public = Uuid::new_v4();
    w.publish(&w.a, "private-document-fixture", vec![
        json!({"id":secret,"path":"private/proposal.md","content":okf("Feature","Confidential proposal","  status: proposed\n","uniqueconfidentialneedle")}),
        json!({"id":public,"path":"public/reference.md","content":okf("Feature","Public reference",&format!("  links:\n    - rel: references\n      target: {secret}\n"),"publicneedle")}),
    ]).await?;
    // Warm the shared graph before a narrower resource policy is installed.
    assert!(
        w.agent(&w.b, "knowledge.get", json!({"id":secret}))
            .await
            .is_ok()
    );
    execute_native(&w.state, member_context, "knowledge.draft", &json!({"action":"save","operationId":"before-private","baseRevision":w.head().await?,"files":[{"id":secret,"path":"private/proposal.md","content":okf("Feature","Confidential proposal","  status: proposed\n","uniqueconfidentialneedle")}]})).await?;
    let private_thread = Uuid::new_v4();
    let public_thread = Uuid::new_v4();
    let mut tx = w.state.pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(public_thread).bind(w.org).bind(w.project).bind(w.owner).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Public review','Review fixture')",
    )
    .bind(public_thread)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
        .bind(private_thread).bind(w.org).bind(w.project).bind(w.owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
        .bind(secret).bind(w.org).bind(w.project).bind(private_thread).bind(w.owner)
        .bind(json!({"format":"okf","fileId":secret,"projectId":w.project})).execute(&mut *tx).await?;
    w.state
        .authz
        .grant_owner_in_tx(&mut tx, w.org, private_thread, w.owner)
        .await?;
    tx.commit().await?;
    assert!(
        w.state
            .authz
            .check(w.b.actor_id, w.org, secret, "read")
            .await
            .is_err()
    );
    for args in [json!({"id":secret}), json!({"path":"private/proposal.md"})] {
        assert!(matches!(
            w.agent(&w.b, "knowledge.get", args).await,
            Err(AppError::NotFound)
        ));
    }
    for (operation, args) in [
        ("knowledge.list", json!({})),
        (
            "knowledge.search",
            json!({"query":"uniqueconfidentialneedle"}),
        ),
        (
            "knowledge.context",
            json!({"request":"uniqueconfidentialneedle"}),
        ),
        ("knowledge.read", json!({})),
        ("knowledge.neighbors", json!({"id":public})),
    ] {
        let mut result = w.agent(&w.b, operation, args).await?;
        // Context echoes caller input; inspect only returned corpus data.
        result.as_object_mut().unwrap().remove("request");
        assert!(
            !result.to_string().contains("uniqueconfidentialneedle"),
            "{operation}: {result}"
        );
        // The public document may contain its original explicit reference, but no linked node is returned.
        if operation == "knowledge.neighbors" {
            assert_eq!(result["neighbors"], json!([]));
        }
    }
    let proposal = json!({"fileId":secret,"revision":w.head().await?});
    let mut tx = w.state.pool.begin().await?;
    assert!(matches!(
        acceptance::propose(
            &w.state,
            &mut tx,
            w.b.actor_id,
            w.org,
            public_thread,
            &proposal
        )
        .await,
        Err(AppError::Forbidden)
    ));
    tx.rollback().await?;
    let mut tx = w.state.pool.begin().await?;
    acceptance::propose(&w.state, &mut tx, w.owner, w.org, public_thread, &proposal).await?;
    tx.commit().await?;
    assert_eq!(
        acceptance::proposals(&w.state, w.b.actor_id, w.org, public_thread).await?,
        json!([])
    );
    assert_eq!(
        acceptance::proposals(&w.state, w.owner, w.org, public_thread)
            .await?
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let owner = w.agent(&w.a, "knowledge.get", json!({"id":secret})).await?;
    assert!(owner.to_string().contains("uniqueconfidentialneedle"));
    let mut audience = owner_context.clone();
    audience.audience = vec![w.owner, w.b.actor_id];
    let shared = execute_native(&w.state, &audience, "knowledge.get", &json!({"id":secret})).await;
    assert!(matches!(shared, Err(AppError::NotFound)), "{shared:?}");
    let revision = w.head().await?;
    for kind in ["document_revisions", "document_revision"] {
        let history = crate::intelligence::workspace::execute(
            &w.state,
            &audience,
            "workspace.context",
            json!({"kind":kind,"id":public,"revision":revision}),
        )
        .await?;
        if kind == "document_revisions" {
            assert!(!history.as_array().unwrap().is_empty());
            assert_eq!(history[0]["id"], history[0]["revision"]);
        } else {
            assert!(
                history["content"]
                    .as_str()
                    .unwrap()
                    .contains("publicneedle")
            );
            assert_eq!(history["documentId"], json!(public));
        }
        let private = crate::intelligence::workspace::execute(
            &w.state,
            &audience,
            "workspace.context",
            json!({"kind":kind,"id":secret,"revision":revision}),
        )
        .await;
        assert!(matches!(private, Err(AppError::NotFound)), "{private:?}");
    }
    let restored = execute_native(
        &w.state,
        member_context,
        "knowledge.draft",
        &json!({"action":"restore"}),
    )
    .await?;
    assert_eq!(
        restored["files"],
        json!([]),
        "revoked linked content survived in draft"
    );
    let mut tx = w.state.pool.begin().await?;
    w.state
        .authz
        .grant_participant_role_in_tx(&mut tx, w.org, w.project, w.owner, w.b.actor_id)
        .await?;
    tx.commit().await?;
    let mut tx = w.state.pool.begin().await?;
    let decision = acceptance::decide_tx(
        &w.state,
        &mut tx,
        w.b.actor_id,
        w.org,
        w.project,
        None,
        "approve-private",
        acceptance::Decide {
            file_id: secret,
            revision: w.head().await?,
            action: "accept".into(),
            rationale: String::new(),
        },
        acceptance::Channel::Studio,
    )
    .await;
    assert!(matches!(decision, Err(AppError::Forbidden)), "{decision:?}");
    tx.rollback().await?;
    let (head, files) = w.files().await?;
    for (op, change) in [
        ("edit-private", 0),
        ("remove-private", 1),
        ("rename-private", 2),
    ] {
        let mut candidate = files.clone();
        if change == 1 {
            candidate.retain(|f| f["id"] != json!(secret));
        } else {
            for file in &mut candidate {
                if file["id"] == json!(secret) {
                    if change == 0 {
                        file["content"] = json!(okf(
                            "Feature",
                            "Confidential proposal",
                            "  status: proposed\n",
                            "changed"
                        ));
                    } else {
                        file["path"] = json!("renamed.md");
                    }
                }
            }
        }
        assert!(matches!(
            w.agent(
                &w.b,
                "knowledge.publish",
                json!({"operationId":op,"expectedRevision":head,"files":candidate})
            )
            .await,
            Err(AppError::Forbidden)
        ));
    }
    w.agent(
        &w.b,
        "knowledge.publish",
        json!({"operationId":"preserve-private","expectedRevision":head,"files":files}),
    )
    .await?;
    w.decide("accept-private", secret, w.head().await?, "accept")
        .await?;
    let accepted = acceptance::current(&w.state, w.b.actor_id, w.org, w.project, None).await?;
    assert!(!accepted.to_string().contains("Confidential proposal"));
    let accepted = acceptance::current(&w.state, w.owner, w.org, w.project, None).await?;
    assert!(accepted.to_string().contains("Confidential proposal"));
    Ok(())
}

fn required(package: &Value, id: Uuid) -> Option<Value> {
    package["applicableDecisions"]
        .as_array()?
        .iter()
        .chain(package["method"].as_array()?)
        .find(|d| d["id"] == json!(id))
        .cloned()
}

/// CONTEXT-02: graph-aware required guidance at the service boundary. A billing
/// feature binds an accepted constraint that shares no words with the request;
/// eleven keyed decisions, scoped methods, a pending replacement, an unreadable
/// linked decision and the unrelated control are all reported explicitly.
async fn graph_aware_context(w: &World, control: Uuid) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4;
    let (feature, ledger, hold, cadence, scope, proposal) = (id(), id(), id(), id(), id(), id());
    let (billing_method, mobile_method) = (id(), id());
    let keyed: Vec<Uuid> = (0..10).map(|_| id()).collect();
    let mut files = vec![
        json!({"id":feature,"path":"features/invoice-export.md","content":okf("Feature","Invoice CSV export","  applies_to: [invoice-export]\n  links:\n    - rel: constrained_by\n      target: ../decisions/minor-units.md\n    - rel: constrained_by\n      target: ../decisions/legal-hold.md\n    - rel: references\n      target: ../decisions/report-cadence.md\n","Exports invoices for finance.")}),
        json!({"id":ledger,"path":"decisions/minor-units.md","content":okf("Decision","Monetary amounts are integers of minor units","  status: proposed\n","Never use floating point for money.")}),
        json!({"id":hold,"path":"decisions/legal-hold.md","content":okf("Decision","Records under legal hold are withheld","  status: proposed\n","uniquelegalholdneedle")}),
        json!({"id":cadence,"path":"decisions/report-cadence.md","content":okf("Decision","Monthly report cadence","  status: proposed\n","Reports are monthly.")}),
        json!({"id":billing_method,"path":"methods/billing.md","content":okf("Method","Reconcile exported totals","  status: proposed\n  applies_to: [invoice-export]\n","Compare exported totals with the ledger.")}),
        json!({"id":mobile_method,"path":"methods/mobile.md","content":okf("Method","Test on two device sizes","  status: proposed\n  applies_to: [mobile-app]\n","Use a phone and a tablet.")}),
        json!({"id":scope,"path":"scope/finance-download.md","content":okf("Scope","Finance spreadsheet download","  status: proposed\n  applies_to: [invoice-export]\n  links:\n    - rel: depends_on\n      target: ../features/invoice-export.md\n","Finance downloads a spreadsheet.")}),
    ];
    for (i, k) in keyed.iter().enumerate() {
        files.push(json!({"id":k,"path":format!("decisions/export-{i}.md"),"content":okf("Decision",&format!("Export rule {i}"),"  status: proposed\n  applies_to: [invoice-export]\n",&format!("Rule {i}."))}));
    }
    w.publish(&w.a, "context-02-seed", files).await?;
    let accepted: Vec<Uuid> = [ledger, hold, cadence, billing_method, mobile_method, scope]
        .into_iter()
        .chain(keyed.iter().copied())
        .collect();
    for (i, file) in accepted.iter().enumerate() {
        w.decide(
            &format!("context-02-accept-{i}"),
            *file,
            w.head().await?,
            "accept",
        )
        .await?;
    }
    w.publish(&w.b, "context-02-pending", vec![json!({"id":proposal,"path":"decisions/minor-units-v2.md","content":okf("Decision","Amounts use decimal strings",&format!("  status: proposed\n  supersedes: {ledger}\n"),"Proposed replacement.")})]).await?;

    let request = "Let finance download each invoice as a spreadsheet";
    // The work bound to the scope asks for its context. A scope seeds only explicitly: it is
    // the work order of one delivery, never matched by its words (context.rs,
    // `seeds_by_relevance`).
    let owner = w
        .agent(
            &w.a,
            "knowledge.context",
            json!({"request":request,"seeds":[scope]}),
        )
        .await?;
    assert_eq!(owner["selection"]["complete"], json!(true), "{owner}");
    let linked = required(&owner, ledger)
        .unwrap_or_else(|| panic!("linked constraint with different wording: {owner}"));
    assert_eq!(linked["why"][0]["kind"], "link", "{linked}");
    let hop = linked["why"][0]["path"]
        .as_array()
        .and_then(|p| p.last())
        .cloned()
        .unwrap();
    assert_eq!(hop["rel"], "constrained_by", "{linked}");
    assert_eq!(hop["from"], json!(feature));
    assert_eq!(hop["to"], json!(ledger));
    assert_eq!(linked["standing"], "accepted");
    assert_eq!(linked["contentSha256"].as_str().map(str::len), Some(64));
    assert_eq!(linked["pendingReplacements"][0]["id"], json!(proposal));
    assert_eq!(linked["pendingReplacements"][0]["standing"], "proposed");
    assert!(required(&owner, hold).is_some());
    for k in &keyed {
        assert!(
            required(&owner, *k).is_some(),
            "keyed decision {k} dropped: {owner}"
        );
    }
    assert!(owner["applicableDecisions"].as_array().unwrap().len() > 8);
    assert!(required(&owner, billing_method).is_some());
    assert!(required(&owner, mobile_method).is_none());
    assert!(ids(&owner["selection"]["excludedMethods"]).contains(&mobile_method.to_string()));
    assert!(
        required(&owner, cadence).is_none(),
        "a reference became policy"
    );
    assert!(
        required(&owner, control).is_none(),
        "unrelated control leaked"
    );
    assert!(
        required(&owner, proposal).is_none(),
        "a proposal became guidance"
    );

    // B cannot read the hold decision: the gap is explicit and nothing leaks.
    let hidden_thread = id();
    let mut tx = w.state.pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)")
        .bind(hidden_thread).bind(w.org).bind(w.project).bind(w.owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
        .bind(hold).bind(w.org).bind(w.project).bind(hidden_thread).bind(w.owner)
        .bind(json!({"format":"okf","fileId":hold,"projectId":w.project})).execute(&mut *tx).await?;
    w.state
        .authz
        .grant_owner_in_tx(&mut tx, w.org, hidden_thread, w.owner)
        .await?;
    tx.commit().await?;
    let member = w
        .agent(
            &w.b,
            "knowledge.context",
            json!({"request":request,"seeds":[feature]}),
        )
        .await?;
    assert_eq!(member["selection"]["complete"], json!(false), "{member}");
    let gap = &member["selection"]["unresolved"][0];
    assert_eq!(gap["gap"], "missing_or_unreadable");
    assert_eq!(gap["target"], "../decisions/legal-hold.md");
    assert!(!member.to_string().contains(&hold.to_string()));
    assert!(!member.to_string().contains("uniquelegalholdneedle"));
    let large = okf("Note", "Appendix", "", &"a".repeat(320 * 1024));
    w.publish(
        &w.a,
        "paged-appendices",
        ["decisions/appendix.md", "decisions/legal-hold/appendix.md"]
            .map(|path| {
                json!({
                    "id": id(), "path": path, "content": large
                })
            })
            .to_vec(),
    )
    .await?;
    let full = w.agent(&w.b, "knowledge.read", json!({})).await?;
    let mut paged = Vec::new();
    let mut after = Value::Null;
    let mut pages = 0;
    loop {
        pages += 1;
        let page = w
            .agent(
                &w.b,
                "knowledge.read",
                json!({
                    "revision": full["revision"], "page": {"after": after}
                }),
            )
            .await?;
        let files = page["files"].as_array().unwrap();
        paged.extend(
            files
                .iter()
                .map(|file| file["path"].as_str().unwrap().to_owned()),
        );
        after = page["next"].clone();
        if after.is_null() {
            break;
        }
        assert_eq!(Some(&after), files.last().map(|file| &file["path"]));
    }
    let mut expected: Vec<_> = full["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    expected.sort_unstable();
    assert!(pages > 1);
    assert_eq!(paged, expected);
    assert!(
        required(&member, ledger).is_some(),
        "resolvable guidance stays listed"
    );
    let refused = context::bind(&w.state, &w.b, scope, "Build the finance download").await;
    assert!(
        matches!(&refused, Err(AppError::Conflict(m)) if m.contains("missing_or_unreadable")),
        "{refused:?}"
    );
    // The owner's live permissions still bind everything, pinned by exact revision.
    let binding = context::bind(&w.state, &w.a, scope, "Build the finance download").await?;
    let head = w.head().await?;
    assert_eq!(binding["revision"], json!(head));
    let pinned: Vec<&Value> = binding["decisions"].as_array().unwrap().iter().collect();
    for must in keyed.iter().chain([&ledger, &hold]) {
        let pin = pinned
            .iter()
            .find(|d| d["fileId"] == json!(must))
            .unwrap_or_else(|| panic!("{must} missing from {binding}"));
        assert_eq!(pin["revision"], json!(head));
        assert_eq!(pin["contentSha256"].as_str().map(str::len), Some(64));
        assert!(pin["why"].as_array().is_some_and(|w| !w.is_empty()));
    }
    assert!(!pinned.iter().any(|d| d["fileId"] == json!(control)
        || d["fileId"] == json!(cadence)
        || d["fileId"] == json!(proposal)));
    let methods: Vec<String> = binding["method"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["fileId"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        methods.contains(&billing_method.to_string())
            && !methods.contains(&mobile_method.to_string()),
        "{binding}"
    );
    assert_eq!(binding["selection"]["complete"], json!(true));

    // A bounded walk says when it was cut short.
    let walk = w
        .agent(
            &w.a,
            "knowledge.neighbors",
            json!({"id":feature,"direction":"out","limit":1}),
        )
        .await?;
    assert_eq!(walk["complete"], json!(false));
    assert_eq!(walk["limitReached"], json!(true));
    let full = w
        .agent(
            &w.a,
            "knowledge.neighbors",
            json!({"id":feature,"direction":"out","depth":1,"limit":100}),
        )
        .await?;
    assert_eq!(full["neighbors"].as_array().unwrap().len(), 3);
    Ok(scope)
}

fn bound_methods(binding: &Value) -> Vec<String> {
    binding["method"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| m["fileId"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn lesson(title: &str, capture: &str, extra: &str, body: &str) -> String {
    okf(
        "Lesson",
        title,
        &format!(
            "  status: proposed\n  applies_to: [invoice-export]\n  capture_id: {capture}\n  source: [\"conversation:delivery-review/event:42\", \"result:results/finance-download.md\"]\n  rationale: A person corrected the first export.\n{extra}"
        ),
        body,
    )
}

/// LEARN-02 at the service boundary: a correction becomes a proposed lesson with
/// provenance; only the exact accepted revision changes the next relevant binding;
/// an unrelated scope is unaffected; correction, rejection and retirement are
/// inspectable and never self-authorized.
async fn learning_loop(w: &World, relevant_scope: Uuid) -> anyhow::Result<()> {
    let id = Uuid::new_v4;
    let (first, unrelated) = (id(), id());
    let capture = format!("correction-{}", id());
    // An unrelated control scope with its own accepted scoped method.
    w.publish(&w.a, "learn-02-control", vec![json!({"id":unrelated,"path":"scope/mobile-onboarding.md","content":okf("Scope","Mobile onboarding tips","  status: proposed\n  applies_to: [mobile-app]\n","Show three tips on first launch.")})]).await?;
    w.decide(
        "learn-02-accept-control",
        unrelated,
        w.head().await?,
        "accept",
    )
    .await?;
    let baseline =
        context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?;
    let control_before = context::bind(&w.state, &w.a, unrelated, "Build onboarding tips").await?;

    // Chief captures the correction as a proposal; retries cannot duplicate it.
    let body = "Spreadsheet exports start with a UTF-8 byte order mark so accented customer names open correctly; verify by opening the file, not only by parsing it.";
    w.publish(&w.b, "learn-02-propose", vec![json!({"id":first,"path":"lessons/export-bom.md","content":lesson("Exports carry a UTF-8 byte order mark",&capture,"",body)})]).await?;
    let duplicate = w.publish(&w.b, "learn-02-duplicate", vec![json!({"id":id(),"path":"lessons/export-bom-again.md","content":lesson("Exports carry a BOM",&capture,"",body)})]).await;
    assert!(
        matches!(duplicate, Err(AppError::Conflict(_))),
        "{duplicate:?}"
    );
    let unscoped = w.publish(&w.b, "learn-02-unscoped", vec![json!({"id":id(),"path":"lessons/vague.md","content":okf("Lesson","Be careful",&format!("  status: proposed\n  capture_id: other-{}\n  source: [x]\n", id()),"Be careful.")})]).await;
    // A lesson carries its topic (decision 73f6eecd): one without applies_to is refused,
    // and the recovery asks for it.
    assert!(
        matches!(&unscoped, Err(AppError::ConflictWithRecovery { recovery, .. }) if recovery.contains("applies_to")),
        "{unscoped:?}"
    );
    let proposed =
        context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?;
    assert!(
        !bound_methods(&proposed).contains(&first.to_string()),
        "a proposal changed guidance"
    );
    assert_eq!(bound_methods(&proposed), bound_methods(&baseline));

    // A person accepts what they reviewed: an unrelated edit since does not stale the review.
    let reviewed = w.head().await?;
    w.publish(
        &w.a,
        "learn-02-unrelated-edit",
        vec![json!({"id":id(),"path":"notes/aside.md","content":"---\ntype: Note\n---\nAside.\n"})],
    )
    .await?;
    let accepted = w
        .decide("learn-02-accept", first, reviewed, "accept")
        .await?;
    let head = w.head().await?;
    assert_eq!(accepted["revision"], json!(head));

    // A fresh relevant binding now carries the lesson, pinned exactly; the
    // unrelated control's binding is unchanged.
    let after = context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?;
    let pinned = after["method"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["fileId"] == json!(first))
        .cloned()
        .expect("accepted lesson bound");
    assert_eq!(pinned["revision"], json!(head));
    assert_eq!(pinned["type"], "Lesson");
    assert_eq!(pinned["contentSha256"].as_str().map(str::len), Some(64));
    assert_eq!(pinned["why"][0]["kind"], "appliesTo", "{pinned}");
    let control_after = context::bind(&w.state, &w.a, unrelated, "Build onboarding tips").await?;
    assert_eq!(
        bound_methods(&control_after),
        bound_methods(&control_before),
        "unrelated work changed"
    );
    assert!(!bound_methods(&control_after).contains(&first.to_string()));

    // Correction: a replacement supersedes the lesson only when accepted.
    let revised = id();
    w.publish(&w.b, "learn-02-correct", vec![json!({"id":revised,"path":"lessons/export-bom-v2.md","content":lesson("Exports carry a BOM and CRLF line endings",&format!("{capture}-revision"),&format!("  supersedes: {first}\n"),body)})]).await?;
    assert!(
        bound_methods(
            &context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?
        )
        .contains(&first.to_string())
    );
    w.decide(
        "learn-02-accept-correction",
        revised,
        w.head().await?,
        "accept",
    )
    .await?;
    let corrected = bound_methods(
        &context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?,
    );
    assert!(corrected.contains(&revised.to_string()) && !corrected.contains(&first.to_string()));
    let old = w.agent(&w.b, "knowledge.get", json!({"id":first})).await?;
    assert_eq!(old["document"]["status"], "superseded");

    // Rejection: a rejected lesson never binds.
    let rejected = id();
    w.publish(&w.b, "learn-02-propose-rejected", vec![json!({"id":rejected,"path":"lessons/skip-bom.md","content":lesson("Skip the byte order mark",&format!("other-{}", id()),"",body)})]).await?;
    w.decide("learn-02-reject", rejected, w.head().await?, "reject")
        .await?;
    assert!(
        !bound_methods(
            &context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?
        )
        .contains(&rejected.to_string())
    );

    // Retirement: only an authorized person; future guidance excludes it, the
    // bytes and receipts remain.
    let mut tx = w.state.pool.begin().await?;
    let denied = acceptance::decide_tx(
        &w.state,
        &mut tx,
        w.b.actor_id,
        w.org,
        w.project,
        None,
        "learn-02-b-retires",
        acceptance::Decide {
            file_id: revised,
            revision: w.head().await?,
            action: "retire".into(),
            rationale: String::new(),
        },
        acceptance::Channel::Studio,
    )
    .await;
    tx.rollback().await?;
    assert!(matches!(denied, Err(AppError::Forbidden)), "{denied:?}");
    w.decide("learn-02-retire", revised, w.head().await?, "retire")
        .await?;
    let retired = bound_methods(
        &context::bind(&w.state, &w.a, relevant_scope, "Build the finance download").await?,
    );
    assert!(!retired.contains(&revised.to_string()));
    assert_eq!(
        retired,
        bound_methods(&baseline),
        "retirement restores the prior guidance"
    );
    let audit = w
        .agent(&w.a, "knowledge.get", json!({"id":revised}))
        .await?;
    assert_eq!(audit["document"]["status"], "retired");
    assert_eq!(audit["document"]["standing"], "historical");
    assert!(
        audit["document"]["content"]
            .as_str()
            .unwrap()
            .contains("retired_by")
    );
    let receipts = acceptance::receipts(&w.state, w.project, revised).await?;
    let actions: Vec<&str> = receipts
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["action"].as_str())
        .collect();
    assert!(
        actions.contains(&"retire") && actions.contains(&"accept"),
        "{receipts}"
    );
    let again = w
        .decide("learn-02-retire-again", revised, w.head().await?, "retire")
        .await;
    // Retiring what is already retired changes nothing instead of refusing.
    assert_eq!(again?["unchanged"], true);
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; measures high-load dreaming, contention backoff, and chat latency"]
async fn postgres_knowledge_dreaming_high_load_and_chat_latency() -> anyhow::Result<()> {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use tower::ServiceExt;

    let _ = tracing_subscriber::fmt()
        .with_env_filter("studio::knowledge_files::maintenance=info")
        .with_test_writer()
        .try_init();
    let scratch = studio_db::test_util::TestSchema::create("dreaming_high_load", 12).await?;
    let opts = scratch.options();
    let pool_with = |max_conns: u32| {
        let opts = opts.clone();
        async move {
            Ok::<_, anyhow::Error>(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(max_conns)
                    .connect_with(opts)
                    .await?,
            )
        }
    };
    let live_pool = pool_with(12).await?;
    let bg_pool = pool_with(2).await?;
    let load_pool = pool_with(6).await?;

    let result: anyhow::Result<()> = async {
        studio_db::migrate(&live_pool).await?;
        let storage = Storage::configured()?;
        let config = Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "dreaming-high-load".into(),
            smoke_token: Some("dreaming-smoke".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        });
        let authz = Arc::new(crate::authz::Authorization::new(live_pool.clone()).await?);
        let live_state = AppState {
            pool: live_pool.clone(),
            config: config.clone(),
            authz: authz.clone(),
        };
        let bg_state = AppState {
            pool: bg_pool.clone(),
            config: config.clone(),
            authz: Arc::new(authz.on_pool(bg_pool.clone())),
        };

        // Seed org, project, owner, browser session, and duplicate OKF documents.
        let project = Uuid::new_v4();
        let owner = Uuid::new_v4();
        let mut tx = live_pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let org = live_state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Dream Project','dream')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let token = "d".repeat(43);
        let csrf = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,$4,'smoke',now()+interval '1 hour')")
            .bind(Uuid::new_v4())
            .bind(owner)
            .bind(digest(token.as_bytes()))
            .bind(&csrf)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons,next_review) VALUES($1,$2,true,6,now())")
            .bind(project)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let dup_body = okf(
            "reference",
            "Foundry dreaming baseline",
            "",
            "Duplicate guidance used to verify high-load dreaming completes immediately.",
        );
        let seed_pair = |tag: &str, id_a: Uuid, id_b: Uuid| {
            let live_state = live_state.clone();
            let storage = storage.clone();
            let dup_body = dup_body.clone();
            let tag = tag.to_owned();
            async move {
                let mut tx = live_state.pool.begin().await?;
                let head = head(&live_state, project).await?;
                let updates = vec![
                    (id_a, format!("documents/{tag}-a.md"), dup_body.clone()),
                    (id_b, format!("documents/{tag}-b.md"), dup_body),
                ];
                apply_system_tx(
                    &live_state,
                    &mut tx,
                    project,
                    owner,
                    &format!("seed-{tag}"),
                    head,
                    updates,
                    &storage,
                )
                .await?;
                tx.commit().await?;
                Ok::<_, anyhow::Error>(())
            }
        };
        seed_pair("fresh", Uuid::new_v4(), Uuid::new_v4()).await?;

        // Start sustained 400+ tx/s background load against Postgres.
        let stop_load = Arc::new(AtomicBool::new(false));
        let mut load_tasks = Vec::new();
        for _ in 0..6 {
            let pool = load_pool.clone();
            let stop = stop_load.clone();
            load_tasks.push(tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    let _ = sqlx::query_scalar::<_, i32>("SELECT 1")
                        .fetch_one(&pool)
                        .await;
                }
            }));
        }
        // Measure actual Postgres tx/s over 1 second.
        async fn xact(pool: &sqlx::PgPool) -> Result<i64, sqlx::Error> {
            sqlx::query_scalar::<_, i64>(
                "SELECT xact_commit + xact_rollback FROM pg_stat_database WHERE datname = current_database()",
            )
            .fetch_one(pool)
            .await
        }
        let t0 = Instant::now();
        let x0 = xact(&live_pool).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let x1 = xact(&live_pool).await?;
        let measured_tps = (x1 - x0) as f64 / t0.elapsed().as_secs_f64();
        assert!(
            measured_tps >= 300.0,
            "expected sustained load >= 300 tx/s, got {measured_tps:.1} tx/s"
        );

        // 1. Fresh start under 400+ tx/s: review completes on the first tick with zero warm-up.
        let fresh_start = Instant::now();
        let step = || async {
            Ok::<_, AppError>(matches!(maintenance::run_due(&bg_state,Some(&live_pool),review_fixture).await?,maintenance::TickOutcome::BackedOff{..}))
        };
        let backed = step().await?;
        let fresh_ms = fresh_start.elapsed().as_millis() as u64;
        assert!(!backed, "steady high tx/s must not trigger contention backoff");
        let completed_after_fresh: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM knowledge_maintenance_runs WHERE project_id = $1 AND state = 'completed'",
        )
        .bind(project)
        .fetch_one(&live_pool)
        .await?;
        assert_eq!(completed_after_fresh, 1, "fresh start completed 1 review immediately");

        // 2. Simulated Studio restart under 400+ tx/s: brand-new state still completes on first tick.
        seed_pair("restart", Uuid::new_v4(), Uuid::new_v4()).await?;
        sqlx::query("UPDATE knowledge_maintenance_projects SET next_review = now() WHERE project_id = $1")
            .bind(project)
            .execute(&live_pool)
            .await?;
        let restart_start = Instant::now();
        let backed_restart = step().await?;
        let restart_ms = restart_start.elapsed().as_millis() as u64;
        assert!(!backed_restart);
        let completed_after_restart: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM knowledge_maintenance_runs WHERE project_id = $1 AND state = 'completed'",
        )
        .bind(project)
        .fetch_one(&live_pool)
        .await?;
        assert_eq!(completed_after_restart, 2);

        // 3. Contention backoff when live pool is saturated (all 12 live connections busy).
        sqlx::query("UPDATE knowledge_maintenance_projects SET next_review = now() WHERE project_id = $1")
            .bind(project)
            .execute(&live_pool)
            .await?;
        let mut held = Vec::new();
        for _ in 0..12 {
            held.push(live_pool.acquire().await?);
        }
        let backed_contended = step().await?;
        assert!(backed_contended, "saturated live pool must make dreaming back off");
        drop(held);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let backed_recovered = step().await?;
        assert!(!backed_recovered, "dreaming resumes immediately once live contention clears");

        // 4. Measure live request-path latency (dreaming idle vs dreaming active on 2-conn bg_pool).
        let cookie = format!(
            "studio-session-{}={token}",
            &digest(b"http://localhost")[..12]
        );
        let app = studio::router().with_state(live_state.clone());
        let doc_uri = format!("/api/v1/projects/{project}/knowledge/documents");
        let measure_latencies = |app: axum::Router, count: usize| {
            let cookie = cookie.clone();
            let csrf = csrf.clone();
            let doc_uri = doc_uri.clone();
            async move {
                let mut samples_ms = Vec::with_capacity(count);
                for _ in 0..count {
                    let t = Instant::now();
                    let req = Request::builder()
                        .method("GET")
                        .uri(&doc_uri)
                        .header("cookie", &cookie)
                        .header("origin", "http://localhost")
                        .header("x-studio-csrf", &csrf)
                        .body(Body::empty())
                        .unwrap();
                    let resp = app.clone().oneshot(req).await.unwrap();
                    assert!(resp.status().is_success());
                    let _ = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
                    samples_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                }
                samples_ms.sort_by(f64::total_cmp);
                let pct = |p: f64| -> f64 {
                    let idx = ((samples_ms.len() as f64 * p).floor() as usize)
                        .min(samples_ms.len() - 1);
                    (samples_ms[idx] * 100.0).round() / 100.0
                };
                (pct(0.50), pct(0.95), pct(0.99))
            }
        };

        // Warm caches once before measuring.
        let _ = measure_latencies(app.clone(), 10).await;
        let (idle_p50, idle_p95, idle_p99) = measure_latencies(app.clone(), 120).await;

        let stop_dream = Arc::new(AtomicBool::new(false));
        let dream_handle = {
            let bg_state = bg_state.clone();
            let live_pool = live_pool.clone();
            let stop = stop_dream.clone();
            tokio::spawn(async move {
                let mut runs = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let _ = sqlx::query(
                        "UPDATE knowledge_maintenance_projects SET next_review = now() WHERE project_id = $1",
                    )
                    .bind(project)
                    .execute(&bg_state.pool)
                    .await;
                    if let Ok(maintenance::TickOutcome::Ran { .. }) =
                        maintenance::run_due(&bg_state, Some(&live_pool), review_fixture).await
                    {
                        runs += 1;
                    }
                }
                runs
            })
        };
        let (active_p50, active_p95, active_p99) = measure_latencies(app.clone(), 120).await;
        stop_dream.store(true, Ordering::Relaxed);
        let concurrent_dream_runs = dream_handle.await?;

        stop_load.store(true, Ordering::Relaxed);
        for task in load_tasks {
            let _ = task.await;
        }

        let summary = json!({
            "measuredTps": (measured_tps * 10.0).round() / 10.0,
            "freshStartReviewMs": fresh_ms,
            "restartReviewMs": restart_ms,
            "backedOffWhenLivePoolSaturated": backed_contended,
            "recoveredAfterContention": !backed_recovered,
            "concurrentDreamRunsDuringLatencyTest": concurrent_dream_runs,
            "chatLatencyWithoutDreamingMs": { "p50": idle_p50, "p95": idle_p95, "p99": idle_p99 },
            "chatLatencyDuringDreamingMs": { "p50": active_p50, "p95": active_p95, "p99": active_p99 },
        });
        println!("DREAMING_BENCHMARK_JSON={summary}");
        Ok(())
    }
    .await;

    load_pool.close().await;
    bg_pool.close().await;
    live_pool.close().await;
    scratch.drop().await?;
    result
}
