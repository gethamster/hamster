use super::*;
use crate::intelligence::knowledge as store;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
#[tokio::test]
#[ignore = "requires isolated candidate PostgreSQL with migrations applied"]
async fn postgres_versioned_guidance_scope_and_execution_pins() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&std::env::var("TEST_DATABASE_URL").expect("isolated candidate DB"))
        .await
        .unwrap();
    let authz = Arc::new(
        crate::authz::Authorization::new(pool.clone())
            .await
            .unwrap(),
    );
    let config = crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:17510".parse().unwrap(),
        database_url: String::new(),
        public_origin: "http://localhost:17510".into(),
        web_dir: "web/dist".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "guidance-smoke".into(),
        smoke_token: None,
        local_container: false,
        agent_mcp_url: None,
        agent_oauth_clients: vec![],
        adam_service_secret: None,
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: authz.clone(),
        documents: Arc::new(
            crate::documents::DocumentHub::new(pool.clone())
                .await
                .unwrap(),
        ),
    };
    let org = Uuid::new_v4();
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let role = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    for user in [alice, bob] {
        sqlx::query("INSERT INTO users(id,name,google_subject) VALUES($1,'Guidance smoke',$2)")
            .bind(user)
            .bind(format!("smoke:guidance:{user}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Guidance isolated smoke',$2)")
        .bind(org)
        .bind(format!("guidance-{org}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    for user in [alice, bob] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(user)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(alice)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$2,'Guidance smoke owner',$3,true)").bind(role).bind(org).bind(crate::authz::ACTIONS).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$2,'user',$3,$4,'allow',true,'bootstrap')").bind(Uuid::new_v4()).bind(org).bind(alice).bind(role).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    unsafe {
        std::env::set_var("FOUNDRY_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":"synthetic","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"guidance-fixture"}}).to_string());
    }
    let context = super::super::browser_context(&state, alice, org, None)
        .await
        .unwrap();
    let mut args = json!({"operationId":Uuid::new_v4(),"name":format!("guidance-{}",&org.simple().to_string()[..8]),"title":"Ship safely","description":"Follow the organization's shipping procedure.","markdown":"Check the returned verification evidence.","roles":["chief","product-author"],"enabled":true});
    let mut executable = args.clone();
    executable["files"] = json!({"unsafe.rs":"execute"});
    assert!(
        execute(&state, &context, "guidance.put", executable)
            .await
            .is_err()
    );
    let first = execute(&state, &context, "guidance.put", args.clone())
        .await
        .unwrap();
    let skill = store::id(&first, "id").unwrap();
    let context = super::super::browser_context(&state, alice, org, None)
        .await
        .unwrap();
    assert_eq!(
        execute(&state, &context, "guidance.put", args.clone())
            .await
            .unwrap(),
        first
    );
    let denied = super::super::browser_context(&state, bob, org, None)
        .await
        .unwrap();
    assert!(
        execute(&state, &denied, "guidance.get", json!({"id":skill}))
            .await
            .is_err()
    );
    assert!(
        execute(&state, &denied, "guidance.put", args.clone())
            .await
            .is_err()
    );
    let shared = ExecutionContext {
        audience: vec![alice, bob],
        ..context.clone()
    };
    assert!(
        execute(&state, &shared, "guidance.get", json!({"id":skill}))
            .await
            .is_err()
    );
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'conversation',false,$3)").bind(conversation).bind(org).bind(alice).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'system-agent','synthetic','chief','http://127.0.0.1:1/','guidance-fixture')").bind(conversation).bind(org).bind(alice).bind(format!("guidance:{conversation}")).execute(&pool).await.unwrap();
    let native = ExecutionContext {
        conversation_id: Some(conversation),
        ..context.clone()
    };
    let package = json!({"_executionId":"guidance-smoke-execution","_specialist":"chief"});
    let first_package = execute(&state, &native, "guidance.package", package.clone())
        .await
        .unwrap();
    assert_eq!(first_package["items"][0]["revision"], 1);
    assert!(
        execute(
            &state,
            &native,
            "guidance.package",
            json!({"_executionId":"guidance-child","_specialist":"researcher"})
        )
        .await
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    args["id"] = json!(skill);
    args["operationId"] = json!(Uuid::new_v4());
    args["expectedVersion"] = first["version"].clone();
    args["markdown"] = json!("Use the new verified shipping procedure.");
    let second = execute(&state, &context, "guidance.put", args)
        .await
        .unwrap();
    assert_eq!(second["revision"], 2);
    assert_eq!(
        execute(
            &state,
            &context,
            "guidance.get",
            json!({"id":skill,"revision":1})
        )
        .await
        .unwrap()["markdown"],
        first["markdown"]
    );
    let second_package = execute(&state, &native, "guidance.package", package.clone())
        .await
        .unwrap();
    assert_eq!(second_package["items"][0]["revision"], 2);
    let pins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_guidance_pins WHERE conversation_id=$1 AND skill_id=$2",
    )
    .bind(conversation)
    .bind(skill)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pins, 2);
    execute(
        &state,
        &context,
        "guidance.delete",
        json!({"id":skill,"operationId":Uuid::new_v4(),"expectedVersion":second["version"]}),
    )
    .await
    .unwrap();
    assert!(
        execute(&state, &native, "guidance.package", package)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let source = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'document',$3)",
    )
    .bind(source)
    .bind(org)
    .bind(alice)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,1,$4,$5)").bind(org).bind(conversation).bind(source).bind(alice).bind(context.policy_revision).execute(&pool).await.unwrap();
    let derived=execute(&state,&native,"guidance.put",json!({"operationId":Uuid::new_v4(),"name":format!("derived-{}",&org.simple().to_string()[..8]),"title":"Derived procedure","description":"Follow verified source evidence.","markdown":"Use the source's observed procedure.","roles":["chief"],"enabled":true})).await.unwrap();
    assert_eq!(derived["sources"][0]["sourceId"], source.to_string());
    let fresh = super::super::browser_context(&state, alice, org, None)
        .await
        .unwrap();
    let fresh = ExecutionContext {
        conversation_id: Some(conversation),
        ..fresh
    };
    assert_eq!(
        execute(
            &state,
            &fresh,
            "guidance.package",
            json!({"_executionId":"derived-execution","_specialist":"chief"})
        )
        .await
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        execute(&state, &fresh, "guidance.get", json!({"id":derived["id"]}))
            .await
            .is_err()
    );
    assert!(
        execute(
            &state,
            &fresh,
            "guidance.package",
            json!({"_executionId":"derived-execution","_specialist":"chief"})
        )
        .await
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Connection smoke',$3)")
        .bind(project)
        .bind(org)
        .bind(format!("connection-{project}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(alice).execute(&pool).await.unwrap();
    let request=execute(&state,&fresh,"connection.request",json!({"operationId":Uuid::new_v4(),"projectId":project,"ownership":"personal","provider":"claude"})).await.unwrap();
    assert_eq!(request["state"], "pending");
    let invalid = Uuid::new_v4();
    assert!(
        execute(
            &state,
            &fresh,
            "connection.authorize",
            json!({"id":request["id"],"connectionId":invalid})
        )
        .await
        .is_err()
    );
    let human = super::super::browser_context(&state, alice, org, None)
        .await
        .unwrap();
    assert!(
        execute(
            &state,
            &human,
            "connection.authorize",
            json!({"id":request["id"],"connectionId":invalid})
        )
        .await
        .is_err()
    );
    let connected = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at,last_used_at) VALUES($1,$2,$3,$4,'claude','Verified smoke fixture',now()+interval '1 hour',now())").bind(connected).bind(alice).bind(org).bind(project).execute(&pool).await.unwrap();
    let authorized = execute(
        &state,
        &human,
        "connection.authorize",
        json!({"id":request["id"],"connectionId":connected}),
    )
    .await
    .unwrap();
    assert_eq!(authorized["state"], "authorized");
    assert_eq!(
        execute(
            &state,
            &human,
            "connection.authorize",
            json!({"id":request["id"],"connectionId":connected})
        )
        .await
        .unwrap(),
        authorized
    );
    automation_smoke(&state, &human, &denied, conversation, project, source).await;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(alice)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        execute(
            &state,
            &native,
            "guidance.package",
            json!({"_executionId":"guidance-smoke-execution","_specialist":"chief"})
        )
        .await
        .is_err()
    );
    println!(
        "Guidance PostgreSQL smoke: immutable revisions, pins, scope, role filter, disable, revoke and executable rejection passed."
    );
}

async fn automation_smoke(
    state: &AppState,
    human: &ExecutionContext,
    other: &ExecutionContext,
    conversation: Uuid,
    target: Uuid,
    source: Uuid,
) {
    use chrono::{Timelike, Utc};
    let native = ExecutionContext {
        conversation_id: Some(conversation),
        ..human.clone()
    };
    sqlx::query(
        "UPDATE intelligence_context_sources SET source_version=2 WHERE conversation_id=$1",
    )
    .bind(conversation)
    .execute(&state.pool)
    .await
    .unwrap();
    let mut proposal = json!({"operationId":Uuid::new_v4(),"targetId":target,"targetVersion":1,"action":"agent.invoke","intent":"invocation","arguments":{"objective":"Inspect the verified source."},"expiresAt":Utc::now()+chrono::Duration::hours(1),"maxInvocations":1,"maxAttempts":1,"budgetKind":"bounded_calls","maxModelCalls":3,"maxInputBytes":8192,"maxOutputBytes":4096});
    let mut strict = proposal.clone();
    strict["budgetKind"] = json!("strict_tokens");
    assert!(
        execute(state, &native, "automation.request", strict)
            .await
            .is_err()
    );
    let request = execute(state, &native, "automation.request", proposal.clone())
        .await
        .unwrap();
    assert_eq!(request["state"], "pending");
    assert!(request["grantId"].is_null());
    assert_eq!(
        execute(state, &native, "automation.request", proposal.clone())
            .await
            .unwrap()["id"],
        request["id"]
    );
    let approve = json!({"id":request["id"],"decision":"authorize"});
    assert!(
        execute(state, &native, "automation.authorize", approve.clone())
            .await
            .is_err()
    );
    assert!(
        execute(state, other, "automation.authorize", approve.clone())
            .await
            .is_err()
    );
    let broadened = ExecutionContext {
        audience: vec![human.actor_id, other.actor_id],
        ..native.clone()
    };
    assert!(
        execute(
            state,
            &broadened,
            "automation.get",
            json!({"id":request["id"]})
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE resources SET version=2 WHERE id=$1")
        .bind(target)
        .execute(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        execute(state, human, "automation.get", json!({"id":request["id"]}))
            .await
            .unwrap()["canAuthorize"],
        false
    );
    assert!(
        execute(state, human, "automation.authorize", approve)
            .await
            .is_err()
    );
    proposal["targetVersion"] = json!(2);
    proposal["operationId"] = json!(Uuid::new_v4());
    let request = execute(state, &native, "automation.request", proposal.clone())
        .await
        .unwrap();
    let approve = json!({"id":request["id"],"decision":"authorize"});
    let authorized = execute(state, human, "automation.authorize", approve.clone())
        .await
        .unwrap();
    assert_eq!(authorized["state"], "authorized");
    assert_eq!(authorized["workRef"]["kind"], "invocation");
    assert_eq!(
        execute(state, human, "automation.authorize", approve)
            .await
            .unwrap()["workRef"],
        authorized["workRef"]
    );
    let grant = store::id(&authorized, "grantId").unwrap();
    let bound = ExecutionContext {
        automation_grant_id: Some(grant),
        ..native.clone()
    };
    let mut tx = state.pool.begin().await.unwrap();
    validate_automation_sources_in_tx(state, &mut tx, &bound, grant)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let target_scoped = AppState {
        authz: std::sync::Arc::new(state.authz.within_resource(human.organization_id, target)),
        ..state.clone()
    };
    assert!(
        target_scoped
            .authz
            .check(human.actor_id, human.organization_id, source, "read")
            .await
            .is_err()
    );
    assert!(
        target_scoped
            .authz
            .filter_visible(human.actor_id, human.organization_id, vec![source], "read")
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = state.pool.begin().await.unwrap();
    let approved = with_automation_read_sources_in_tx(&target_scoped, &mut tx, &bound, grant)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    approved
        .authz
        .check(human.actor_id, human.organization_id, source, "read")
        .await
        .unwrap();
    assert!(
        approved
            .authz
            .check(human.actor_id, human.organization_id, source, "edit")
            .await
            .is_err()
    );
    assert!(
        approved
            .authz
            .check(human.actor_id, human.organization_id, source, "delegate")
            .await
            .is_err()
    );
    let sibling = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'document',$3)",
    )
    .bind(sibling)
    .bind(human.organization_id)
    .bind(human.actor_id)
    .execute(&state.pool)
    .await
    .unwrap();
    assert!(
        approved
            .authz
            .check(human.actor_id, human.organization_id, sibling, "read")
            .await
            .is_err()
    );
    assert_eq!(
        approved
            .authz
            .filter_visible(
                human.actor_id,
                human.organization_id,
                vec![source, sibling],
                "read"
            )
            .await
            .unwrap(),
        vec![source]
    );
    let visible = approved
        .authz
        .accessible_resource_ids(human.actor_id, human.organization_id, "document", 100)
        .await
        .unwrap();
    assert!(visible.contains(&source));
    assert!(!visible.contains(&sibling));
    let continuing = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$4,'conversation',$3)").bind(continuing).bind(human.organization_id).bind(human.actor_id).bind(target).execute(&state.pool).await.unwrap();
    sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,application_id,isolated,automation_grant_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'system-agent',true,$5,'synthetic','chief','http://127.0.0.1:1/','guidance-fixture')").bind(continuing).bind(human.organization_id).bind(human.actor_id).bind(format!("continuing:{continuing}")).bind(grant).execute(&state.pool).await.unwrap();
    let mut tx = state.pool.begin().await.unwrap();
    capture_automation_sources_in_tx(state, &mut tx, &bound, grant, continuing)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let propagated:i64=sqlx::query_scalar("SELECT source_version FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=$2").bind(continuing).bind(source).fetch_one(&state.pool).await.unwrap();
    assert_eq!(propagated, 2);
    sqlx::query("UPDATE resources SET version=3 WHERE id=$1")
        .bind(source)
        .execute(&state.pool)
        .await
        .unwrap();
    assert!(
        approved
            .authz
            .check(human.actor_id, human.organization_id, source, "read")
            .await
            .is_err()
    );
    assert!(
        approved
            .authz
            .filter_visible(human.actor_id, human.organization_id, vec![source], "read")
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = state.pool.begin().await.unwrap();
    assert!(
        validate_automation_sources_in_tx(state, &mut tx, &bound, grant)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(&state.pool)
        .await
        .unwrap();
    let mut tx = state.pool.begin().await.unwrap();
    assert!(
        super::super::coordination::grant_authorized(
            state,
            &mut tx,
            &bound,
            grant,
            target,
            "agent.invoke"
        )
        .await
        .is_err()
    );
    tx.rollback().await.unwrap();
    proposal["operationId"] = json!(Uuid::new_v4());
    proposal["intent"] = json!("routine");
    proposal["expiresAt"] = json!(Utc::now() + chrono::Duration::days(1));
    proposal["timezone"] = json!("UTC");
    proposal["weekdays"] = json!([1, 2, 3, 4, 5, 6, 7]);
    proposal["localTime"] = json!(
        (Utc::now() + chrono::Duration::minutes(2))
            .with_second(0)
            .unwrap()
            .format("%H:%M")
            .to_string()
    );
    let request = execute(state, human, "automation.request", proposal)
        .await
        .unwrap();
    let authorized = execute(
        state,
        human,
        "automation.authorize",
        json!({"id":request["id"],"decision":"authorize"}),
    )
    .await
    .unwrap();
    assert_eq!(authorized["workRef"]["kind"], "routine");
    let routine = store::id(&authorized["workRef"], "id").unwrap();
    let stored: Uuid = sqlx::query_scalar("SELECT grant_id FROM intelligence_routines WHERE id=$1")
        .bind(routine)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(stored, store::id(&authorized, "grantId").unwrap());
    let acl_scope = state
        .authz
        .within_resource(human.organization_id, target)
        .within_approved_read_sources(human.organization_id, vec![(source, 3)])
        .unwrap();
    acl_scope
        .check(human.actor_id, human.organization_id, source, "read")
        .await
        .unwrap();
    let role:Uuid=sqlx::query_scalar("SELECT role_id FROM authz_grants WHERE org_id=$1 AND source='bootstrap' AND resource_id=$1 AND subject_id=$2 LIMIT 1").bind(human.organization_id).bind(human.actor_id).fetch_one(&state.pool).await.unwrap();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'deny','manual')").bind(Uuid::new_v4()).bind(human.organization_id).bind(source).bind(human.actor_id).bind(role).execute(&state.pool).await.unwrap();
    assert!(
        acl_scope
            .check(human.actor_id, human.organization_id, source, "read")
            .await
            .is_err()
    );
    assert!(
        acl_scope
            .filter_visible(human.actor_id, human.organization_id, vec![source], "read")
            .await
            .unwrap()
            .is_empty()
    );
    println!(
        "Automation PostgreSQL smoke: pending inert proposals, assigned human only, audience/version/strict-token denial, atomic invocation+routine refs, idempotency and source/grant revocation passed."
    );
}
