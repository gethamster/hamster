//! Signed shared-Chief creation preserves the owning hierarchy and audience.
use super::*;
use sha2::Digest;
async fn native(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    conversation: Uuid,
    session: &str,
    capability: &str,
    args: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let now = Utc::now().timestamp();
    let token = crate::identity_fixture::proof(
        &json!({"iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,"sub":format!("studio:{org}:{conversation}"),"organization_id":org,"actor_id":actor,"conversation_id":conversation,"session_id":session}),
        studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
    )?;
    let response = crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("content-type", "application/json")
                .header("x-adam-tool-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":capability,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let body = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    Ok((status, body))
}
pub(super) async fn exercise(state: &AppState, actor: Uuid, org: Uuid) -> anyhow::Result<()> {
    let reader = Uuid::new_v4();
    let mut fixture = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Shared organization reader')")
        .bind(reader)
        .execute(&mut *fixture)
        .await?;
    assert_eq!(
        state
            .authz
            .bootstrap_org_in_tx(&mut fixture, reader)
            .await?,
        org
    );
    fixture.commit().await?;
    let conversation = crate::integrations::conversations::ensure(
        state,
        actor,
        org,
        Some(org),
        None,
        "shared-creation-chief",
    )
    .await?;
    sqlx::query(
        "UPDATE agent_conversations SET harness_session_id='shared-creation-native' WHERE id=$1",
    )
    .bind(conversation)
    .execute(&state.pool)
    .await?;
    let (status, context) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "context",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(context["audience"].as_array().unwrap().len() > 1);
    assert_eq!(context["resourceId"], json!(org));
    assert!(context["projectId"].is_null());
    assert!(
        context["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "automation.get"),
        "Ordinary Chief retains its own human-request workflow"
    );
    assert!(
        context["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "workspace.action.answer_question")
    );
    assert!(
        !context["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "workspace.action.build")
    );
    let calls: i64 = sqlx::query_scalar("SELECT count(*) FROM intelligence_model_calls")
        .fetch_one(&state.pool)
        .await?;
    let org_goal = json!({"idea":"A shared organization outcome before any repository is selected","threadKind":"goal","operationId":"shared-organization-goal"});
    let (status, organization_goal) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.create_thread",
        org_goal.clone(),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "organization Chief must create work before a project/repository exists: {organization_goal}"
    );
    let (status, project) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "organization.create_project",
        json!({"name":"Shared actual owning project","operationId":"shared-project-create"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let project_id = c::id(&project, "id")?;
    let goal = json!({"idea":"A project outcome","threadKind":"goal","projectId":project_id,"operationId":"shared-project-goal"});
    let (status, goal) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.create_thread",
        goal.clone(),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "exact newly created project must support goal creation: {goal}"
    );
    let goal_id = c::id(&goal, "id")?;
    let (status,initiative)=native(state,org,actor,conversation,"shared-creation-native","workspace.create_thread",json!({"idea":"An initiative implementing the outcome","threadKind":"initiative","projectId":project_id,"parentThreadIds":[goal_id],"operationId":"shared-project-initiative"})).await?;
    assert_eq!(status, StatusCode::OK);
    let initiative_id = c::id(&initiative, "id")?;

    let work = json!({"idea":"Linked preparation work","threadKind":"work","projectId":project_id,"parentThreadIds":[initiative_id],"operationId":"shared-project-work"});
    let (status, created) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.create_thread",
        work.clone(),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "same owning project must support linked work: {created}"
    );
    let work_id = c::id(&created, "id")?;
    let (status, replayed) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.create_thread",
        work,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed["id"], created["id"]);
    let new_build = json!({"threadId":work_id,"operationId":"retired-new-build","expectedVersion":created["version"],"action":"build","payload":{}});
    let (status, _) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.command",
        new_build.clone(),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let denied = crate::workspace::commands::execute_agent(
        state,
        actor,
        work_id,
        crate::workspace::commands::Command {
            operation_id: "retired-new-build".into(),
            expected_version: created["version"].as_i64(),
            action: "build".into(),
            payload: json!({}),
        },
    )
    .await;
    assert!(
        matches!(denied, Err(AppError::Invalid(_))),
        "owning command boundary must also reject a new Build"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM commands WHERE operation_id='retired-new-build'"
        )
        .fetch_one(&state.pool)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM backend_operations WHERE resource_id=$1"
        )
        .bind(work_id)
        .fetch_one(&state.pool)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT version FROM resources WHERE id=$1")
            .bind(work_id)
            .fetch_one(&state.pool)
            .await?,
        created["version"].as_i64().unwrap()
    );
    // Historical completed operations remain readable and keep their exact request identity.
    let mut original = new_build;
    original["operationId"] = json!("historical-build");
    let request = json!({"threadId":work_id,"action":"build","payload":{},"expectedVersion":created["version"]});
    let hash = hex::encode(sha2::Sha256::digest(serde_json::to_vec(&request)?));
    sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request,result,state) VALUES($1,$2,'historical-build','external:build',$3,$4,$5,'complete')")
        .bind(org).bind(actor).bind(hash).bind(&request).bind(json!({"runId":"recorded-run"})).execute(&state.pool).await?;
    let (status, historical) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.command",
        original.clone(),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(historical["id"], created["id"]);
    assert_eq!(historical["version"], created["version"]);
    let pending = json!({"threadId":work_id,"operationId":"historical-pending-build","expectedVersion":created["version"],"action":"build","payload":{}});
    sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request,state) VALUES($1,$2,'historical-pending-build','external:build',$3,$4,'pending')")
        .bind(org).bind(actor).bind(hex::encode(sha2::Sha256::digest(serde_json::to_vec(&request)?))).bind(&request).execute(&state.pool).await?;
    let (status, _) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.command",
        pending,
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "uncertain submissions stay read-only"
    );
    assert_eq!(sqlx::query_scalar::<_,String>("SELECT state FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id='historical-pending-build'").bind(org).bind(actor).fetch_one(&state.pool).await?,"pending");
    original["payload"] = json!({"changed":true});
    let (status, _) = native(
        state,
        org,
        actor,
        conversation,
        "shared-creation-native",
        "workspace.command",
        original,
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(sqlx::query_scalar::<_,serde_json::Value>("SELECT request FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id='historical-build'").bind(org).bind(actor).fetch_one(&state.pool).await?,request);
    for id in [goal_id, initiative_id, work_id] {
        let row = sqlx::query("SELECT parent_id,project_id,private FROM resources WHERE id=$1")
            .bind(id)
            .fetch_one(&state.pool)
            .await?;
        assert_eq!(row.get::<Uuid, _>("parent_id"), project_id);
        assert_eq!(row.get::<Uuid, _>("project_id"), project_id);
        assert!(!row.get::<bool, _>("private"));
        for audience in context["audience"].as_array().unwrap() {
            state
                .authz
                .check(audience.as_str().unwrap().parse()?, org, id, "read")
                .await?;
        }
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM authz_grants WHERE resource_id=ANY($1)")
            .bind(vec![goal_id, initiative_id, work_id])
            .fetch_one(&state.pool)
            .await?,
        0,
        "shared creation inherits permissions instead of granting new access"
    );
    let org_goal_id = c::id(&organization_goal, "id")?;
    let scoped = crate::integrations::conversations::ensure(
        state,
        actor,
        org,
        Some(org_goal_id),
        None,
        "shared-thread-scoped-chief",
    )
    .await?;
    sqlx::query(
        "UPDATE agent_conversations SET harness_session_id='shared-thread-native' WHERE id=$1",
    )
    .bind(scoped)
    .execute(&state.pool)
    .await?;
    let (status,_)=native(state,org,actor,scoped,"shared-thread-native","workspace.create_thread",json!({"idea":"Do not switch a thread-scoped execution into a different project","threadKind":"work","projectId":project_id,"operationId":"shared-forbidden-project-switch"})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM commands WHERE operation_id='shared-forbidden-project-switch'"
        )
        .fetch_one(&state.pool)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_model_calls")
            .fetch_one(&state.pool)
            .await?,
        calls
    );
    Ok(())
}
