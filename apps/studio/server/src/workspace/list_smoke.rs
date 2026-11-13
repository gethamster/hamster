//! The thread list against real Pg: each summary says what the thread's detail shows the same
//! viewer, and nothing the viewer can't read.
use crate::AppState;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_the_thread_list_summarizes_what_each_thread_shows() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_list", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(60), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "thread-list-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let (actor, teammate, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let [work, reviewed, readable_parent, hidden_parent] = [(); 4].map(|_| Uuid::new_v4());
    let [open_discussion, private_discussion] = [(); 2].map(|_| Uuid::new_v4());
    let [document, private_document] = [(); 2].map(|_| Uuid::new_v4());
    let [said, forwarded_hidden, forwarded_readable] = [(); 3].map(|_| Uuid::new_v4());
    // Executions whose sources the member can read, can't read, and that don't name them; a
    // thread asking the member a question; a thread with a visible and a restricted version.
    let [sourced, restricted_run, garbled_run, asking, previewed] = [(); 5].map(|_| Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member'),($2,'Teammate')")
        .bind(actor)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Workspace project','workspace-project')").bind(project).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    // The member's threads, and the teammate's private one the member can't read.
    for (thread, owner, title) in [
        (work, actor, "Checkout"),
        (reviewed, actor, "Reviewed"),
        (readable_parent, actor, "Parent"),
        (hidden_parent, teammate, "Hidden"),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',true,$4)").bind(thread).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, owner)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work',$2,'A brief')").bind(thread).bind(title).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO workspace_thread_parents(child_id,parent_id) VALUES($1,$2),($1,$3)")
        .bind(work)
        .bind(readable_parent)
        .bind(hidden_parent)
        .execute(&mut *tx)
        .await?;
    // An open discussion, and the teammate's private one.
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$4,'conversation',false,$5),($6,$2,$3,$4,'conversation',true,$7)").bind(open_discussion).bind(org).bind(work).bind(project).bind(actor).bind(private_discussion).bind(teammate).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, private_discussion, teammate)
        .await?;
    sqlx::query("INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,'Copy','Settle the button copy'),($3,$2,'Private','Not yours')").bind(open_discussion).bind(work).bind(private_discussion).execute(&mut *tx).await?;
    // The member's message, then one forwarded from the thread they can't read: the latest
    // message they can read is their own. The discussion's latest came from a thread they can.
    let forward = |source: Uuid, destination: Uuid| json!({"sourceId":source,"destinationId":destination,"deliveryId":Uuid::new_v4()});
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,context_id,provenance,created_at) VALUES($1,$2,$3,'Start with checkout','op-1',NULL,'{}',now()-interval '3 minutes'),($4,$2,$5,'Hidden context','op-2',NULL,$6,now()-interval '2 minutes'),($7,$2,$3,'Settle this','op-3',$8,$9,now()-interval '1 minute')")
        .bind(said).bind(work).bind(actor).bind(forwarded_hidden).bind(teammate).bind(forward(hidden_parent, work))
        .bind(forwarded_readable).bind(open_discussion).bind(forward(readable_parent, open_discussion))
        .execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO workspace_pins(user_id,resource_id,thread_id) VALUES($1,$2,$2),($1,$3,$2)",
    )
    .bind(actor)
    .bind(work)
    .bind(open_discussion)
    .execute(&mut *tx)
    .await?;
    // An artifact awaiting the member's review, and the teammate's private one.
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id,data) VALUES($1,$2,$3,$4,'document',false,$5,$6),($7,$2,$3,$4,'document',true,$8,$6)")
        .bind(document).bind(org).bind(reviewed).bind(project).bind(actor)
        .bind(json!({"format":"okf","title":"Checkout plan","path":"plans/checkout.md","revision":Uuid::new_v4()}))
        .bind(private_document).bind(teammate).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, private_document, teammate)
        .await?;
    sqlx::query("INSERT INTO workspace_artifacts(document_id,thread_id) VALUES($1,$2),($3,$2)")
        .bind(document)
        .bind(reviewed)
        .bind(private_document)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO workspace_reviews(id,thread_id,document_id,checkpoint_id,document_version,reviewer_id,requested_by) VALUES($1,$2,$3,$4,1,$5,$6)")
        .bind(Uuid::new_v4()).bind(reviewed).bind(document).bind(Uuid::new_v4()).bind(actor).bind(teammate)
        .execute(&mut *tx).await?;
    // The detail's live refresh is unavailable here, so the stored execution status is one it
    // doesn't change: running, while the phase is building.
    let running = json!({"backend":{"summary":{"status":"running"}}});
    let version = |number: i64, document: Uuid| json!({"id":format!("validation-{number}"),"number":number,"previewId":format!("preview-{number}"),"brief":format!("Brief {number}"),"commit":format!("commit-{number}"),"artifactVersions":[{"documentId":document,"version":1}]});
    let versions = json!({"backendVersions":[version(1, document), version(2, private_document)]});
    for (thread, phase, data) in [
        (sourced, "building", &running),
        (restricted_run, "building", &versions),
        (garbled_run, "building", &running),
        (asking, "prototype", &json!({})),
        (previewed, "discovery", &versions),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id,data) VALUES($1,$2,$3,$3,'thread',true,$4,$5)").bind(thread).bind(org).bind(project).bind(actor).bind(data).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, actor)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief,phase) VALUES($1,'work','Execution','A brief',$2)").bind(thread).bind(phase).execute(&mut *tx).await?;
    }
    for (thread, evidence) in [
        (
            sourced,
            json!({"artifactVersions":[{"documentId":document,"version":1}]}),
        ),
        (
            restricted_run,
            json!({"artifactVersions":[{"documentId":private_document,"version":1}]}),
        ),
        (
            garbled_run,
            json!({"artifactVersions":[{"documentId":"not-a-document","version":1}]}),
        ),
    ] {
        sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,$1::text,'submit',$4)")
            .bind(thread)
            .bind(org)
            .bind(project)
            .bind(evidence)
            .execute(&mut *tx)
            .await?;
    }
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Activity source access',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO member_coding_subscriptions(user_id,claude_saved_at) VALUES($1,now())",
    )
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    for thread in [sourced, restricted_run, garbled_run] {
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id) VALUES($1,'openshell','active',1,$2)")
            .bind(thread).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'activity-access','http://127.0.0.1:1/')")
            .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string()).execute(&mut *tx).await?;
    }
    // Open questions for the member: one on a thread whose sources they can read, one on a
    // thread whose sources they can't, which stays hidden.
    sqlx::query("INSERT INTO workspace_questions(id,thread_id,text,assignee_id) VALUES($1,$2,'Which provider?',$3),($4,$5,'Hidden question',$3)")
        .bind(Uuid::new_v4()).bind(asking).bind(actor).bind(Uuid::new_v4()).bind(restricted_run)
        .execute(&mut *tx).await?;
    tx.commit().await?;

    let list = super::list_threads(&state, actor, Some(org), None).await?;
    let rows = list.as_array().unwrap();
    let row = |id: Uuid| {
        rows.iter()
            .find(|row| row["id"] == json!(id))
            .unwrap_or_else(|| panic!("{id} is listed: {list}"))
    };
    let mut listed: Vec<Uuid> = rows
        .iter()
        .map(|row| serde_json::from_value(row["id"].clone()).unwrap())
        .collect();
    listed.sort();
    let mut readable = vec![
        work,
        reviewed,
        readable_parent,
        sourced,
        restricted_run,
        garbled_run,
        asking,
        previewed,
    ];
    readable.sort();
    assert_eq!(listed, readable, "only the threads the member can read");

    // Pages of three, walked by cursor, give the whole list.
    let mut paged = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let (page, next) =
            super::list::list_thread_page(&state, actor, Some(org), None, cursor.as_deref(), 3)
                .await?;
        paged.extend(page.into_iter().map(|row| row["id"].clone()));
        let Some(next) = next else { break };
        cursor = Some(next);
    }
    // The first page repeats pinned threads from later pages; the client keeps the first copy.
    let mut seen = std::collections::HashSet::new();
    paged.retain(|id| seen.insert(id.to_string()));
    let mut all: Vec<String> = rows.iter().map(|row| row["id"].to_string()).collect();
    let mut walked: Vec<String> = paged.iter().map(Value::to_string).collect();
    all.sort();
    walked.sort();
    assert_eq!(walked, all);
    // Every pinned thread arrives with the first page, however far down it sits.
    let (first, _) = super::list::list_thread_page(&state, actor, Some(org), None, None, 1).await?;
    let pinned: Vec<&Value> = rows
        .iter()
        .filter(|row| row["pinned"] == json!(true))
        .collect();
    assert!(!pinned.is_empty(), "the fixture pins a thread");
    for row in pinned {
        assert!(
            first.iter().any(|item| item["id"] == row["id"]),
            "pinned {}",
            row["id"]
        );
    }

    // The summary agrees with the thread's detail for the same viewer.
    let summary = row(work);
    let detail = super::project_thread(&state, actor, work).await?;
    for field in [
        "title",
        "brief",
        "summary",
        "phase",
        "version",
        "pinned",
        "parentThreadIds",
    ] {
        assert_eq!(summary[field], detail[field], "{field}");
    }
    assert_eq!(summary["parentThreadIds"], json!([readable_parent]));
    assert_eq!(summary["lastMessage"]["id"], json!(said));
    assert_eq!(
        summary["lastMessage"],
        *detail["messages"].as_array().unwrap().last().unwrap()
    );
    let discussions = summary["discussions"].as_array().unwrap();
    assert_eq!(discussions.len(), 1, "{summary}");
    let shown = &detail["discussions"][0];
    for field in ["id", "title", "handoff", "parentId", "pinned"] {
        assert_eq!(discussions[0][field], shown[field], "discussion {field}");
    }
    assert_eq!(discussions[0]["pinned"], json!(true));
    assert_eq!(
        discussions[0]["lastMessage"]["sourceId"],
        json!(readable_parent)
    );
    assert_eq!(
        discussions[0]["lastMessage"],
        *shown["messages"].as_array().unwrap().last().unwrap()
    );
    // Stage and state are the thread's attention, as its status gives it.
    let status = crate::team_work::status(&state, actor, org, work).await?;
    assert_eq!(summary["stage"], status["attention"]["stage"]);
    assert_eq!(summary["state"], status["attention"]["state"]);
    assert_eq!(
        summary["teamWork"],
        json!({"attention": status["attention"]})
    );

    // Each summary field is set by Studio or written by an agent or a person; `read threads`
    // names the written ones as untrusted (content, not instructions). A new field takes a side.
    const SET_BY_STUDIO: [&str; 13] = [
        "id",
        "orgId",
        "projectId",
        "version",
        "runId",
        "threadKind",
        "parentThreadIds",
        "phase",
        "revision",
        "stage",
        "state",
        "pinned",
        "viewerId",
    ];
    for row in rows {
        for field in row.as_object().unwrap().keys() {
            let field = field.as_str();
            assert!(
                SET_BY_STUDIO.contains(&field)
                    != crate::system_mcp::THREAD_LIST_UNTRUSTED.contains(&field),
                "{field} is either set by Studio or written by an agent or a person"
            );
        }
    }

    // An artifact lists its review status and its current version's reviews.
    let artifacts = row(reviewed)["records"]["artifacts"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(artifacts.len(), 1, "{artifacts:?}");
    let artifact: &Value = &artifacts[0];
    assert_eq!(artifact["id"], json!(document));
    assert_eq!(artifact["title"], "Checkout plan");
    assert_eq!(artifact["status"], "pending");
    assert_eq!(artifact["reviews"][0]["reviewerId"], json!(actor));

    // An execution's source access, and the member's open question, decide stage and state
    // alike in the list, the detail and the thread's status.
    for (thread, stage, state_) in [
        (sourced, "Execution in progress", "Working"),
        (restricted_run, "Execution access restricted", "Needs you"),
        (garbled_run, "Execution access restricted", "Needs you"),
        (asking, "Question for you", "Needs you"),
    ] {
        let summary = row(thread);
        let detail = super::project_thread(&state, actor, thread).await?;
        let status = crate::team_work::status(&state, actor, org, thread).await?;
        assert_eq!(
            (summary["stage"].as_str(), summary["state"].as_str()),
            (Some(stage), Some(state_)),
            "{summary}"
        );
        for field in ["stage", "state"] {
            assert_eq!(summary[field], detail[field], "detail {field} of {thread}");
            assert_eq!(
                summary[field], status["attention"][field],
                "status {field} of {thread}"
            );
        }
        if [sourced, restricted_run, garbled_run].contains(&thread) {
            for activity in [
                &summary["teamWork"]["activity"],
                &detail["teamWork"]["activity"],
                &status["activity"],
            ] {
                if thread == sourced {
                    assert_eq!(activity["kind"], "active", "{activity}");
                    assert_eq!(activity["reason"], "running");
                    assert!(activity["execution"]["conversationId"].is_string());
                    assert_eq!(activity["execution"]["generation"], 1);
                } else {
                    assert_eq!(activity["kind"], "restricted", "{activity}");
                    assert_eq!(activity["reason"], "source_access");
                    assert_eq!(activity["execution"], Value::Null);
                }
            }
        }
    }

    // A summary's prototypes are the stored versions the detail shows the member: only with
    // source access, and only those whose sources they can read.
    assert_eq!(row(restricted_run)["records"]["prototypes"], json!([]));
    let prototypes = row(previewed)["records"]["prototypes"].clone();
    assert_eq!(
        prototypes,
        json!([{"id":"preview-1","threadId":previewed,"revision":1,"versionId":"validation-1","brief":"Brief 1"}])
    );
    let detail = super::project_thread(&state, actor, previewed).await?;
    let shown = detail["records"]["prototypes"].as_array().unwrap();
    assert_eq!(shown.len(), 1, "{shown:?}");
    for field in ["id", "threadId", "revision", "versionId", "brief"] {
        assert_eq!(prototypes[0][field], shown[0][field], "prototype {field}");
    }
    // Request scopes apply before pagination, including when no organization filter is given.
    let subtree = AppState {
        authz: Arc::new(state.authz.within_resource(org, work)),
        ..state.clone()
    };
    let (page, next) = super::list::list_thread_page(&subtree, actor, None, None, None, 1).await?;
    assert_eq!(
        page.iter().map(|row| row["id"].clone()).collect::<Vec<_>>(),
        vec![json!(work)]
    );
    assert!(next.is_none(), "out-of-scope rows cannot create a cursor");
    assert_eq!(
        page[0]["parentThreadIds"],
        json!([]),
        "related resources keep their own scope check"
    );
    let approved = AppState {
        authz: Arc::new(
            subtree
                .authz
                .within_approved_read_sources(org, vec![(previewed, 1)])?,
        ),
        ..state.clone()
    };
    let approved_rows = super::list_threads(&approved, actor, None, None).await?;
    assert_eq!(approved_rows.as_array().unwrap().len(), 2);
    assert!(
        approved_rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(previewed))
    );
    sqlx::query("UPDATE resources SET version=2 WHERE id=$1")
        .bind(previewed)
        .execute(&pool)
        .await?;
    let expired_version = super::list_threads(&approved, actor, None, None).await?;
    assert_eq!(
        expired_version.as_array().unwrap().len(),
        1,
        "approved reads require the current version"
    );

    let mut tx = pool.begin().await?;
    let other_org = state.authz.personal_org_in_tx(&mut tx, actor).await?;
    let other_thread = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'thread',true,$3)")
        .bind(other_thread).bind(other_org).bind(actor).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, other_org, other_thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Other organization','A brief')")
        .bind(other_thread).execute(&mut *tx).await?;
    tx.commit().await?;
    let all_orgs = super::list_threads(&state, actor, None, None).await?;
    assert!(
        all_orgs
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(other_thread))
    );
    let project_scope = AppState {
        authz: Arc::new(state.authz.within_project(org, project, Uuid::new_v4())),
        ..state.clone()
    };
    let project_rows = super::list_threads(&project_scope, actor, None, None).await?;
    assert_eq!(project_rows.as_array().unwrap().len(), listed.len());
    assert!(
        !project_rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(other_thread))
    );
    assert_eq!(
        super::list_threads(&project_scope, actor, Some(other_org), None).await?,
        json!([])
    );

    // A list reads permissions and content from one snapshot. A concurrent revocation and
    // message cannot combine old authorization with content written after that revocation.
    let mut snapshot = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *snapshot)
        .await?;
    let (before, _) = super::list::list_thread_page_in_tx(
        &state,
        &mut snapshot,
        actor,
        Some(org),
        None,
        None,
        500,
    )
    .await?;
    let original_message =
        before.iter().find(|row| row["id"] == json!(work)).unwrap()["lastMessage"].clone();
    let denied = Uuid::new_v4();
    let after_message = Uuid::new_v4();
    let mut writer = pool.begin().await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
        .bind(denied).bind(org).bind(work).bind(actor).execute(&mut *writer).await?;
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) VALUES($1,$2,$3,'After revocation','after-revocation')")
        .bind(after_message).bind(work).bind(actor).execute(&mut *writer).await?;
    writer.commit().await?;
    let (during, _) = super::list::list_thread_page_in_tx(
        &state,
        &mut snapshot,
        actor,
        Some(org),
        None,
        None,
        500,
    )
    .await?;
    assert_eq!(
        during.iter().find(|row| row["id"] == json!(work)).unwrap()["lastMessage"],
        original_message
    );
    snapshot.commit().await?;
    let denied_rows = super::list_threads(&state, actor, Some(org), None).await?;
    assert!(
        !denied_rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(work)),
        "the next request sees the deny, including for a pinned thread"
    );
    sqlx::query("DELETE FROM workspace_messages WHERE id=$1")
        .bind(after_message)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(denied)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert_eq!(
        super::list_threads(&state, actor, Some(org), None).await?,
        json!([])
    );
    sqlx::query("UPDATE memberships SET active=true WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;

    Ok(())
}
