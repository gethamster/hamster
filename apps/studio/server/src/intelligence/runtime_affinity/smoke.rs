//! Signed owner routing in the existing isolated PostgreSQL fixture; zero SDK/provider effects.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use chrono::Utc;
use tower::ServiceExt;
async fn request(
    state: &AppState,
    cap: &str,
    args: Value,
    owner: Option<&Profile>,
) -> anyhow::Result<(StatusCode, Value)> {
    let now = Utc::now().timestamp();
    let mut claims = json!({"iss":"system-agent","aud":"studio-broker","sub":"system-agent-channel-broker","iat":now,"exp":now+60,"capability":cap});
    if let Some(p) = owner {
        claims["runtime_url"] = json!(p.runtime_url);
        claims["application_id"] = json!(p.application_id);
        claims["application_revision"] = json!(p.application_revision);
    }
    let token = crate::identity_fixture::proof(
        &claims,
        studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
    )?;
    let response = crate::intelligence::broker::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/agent/broker")
                .header("content-type", "application/json")
                .header("x-system-broker-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":cap,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let data = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    Ok((status, data))
}
fn configure(org: Uuid, p: &Profile) {
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":p.tenant_id,"projectId":p.project_id,"runtimeUrl":p.runtime_url,"applicationId":p.application_id,"revision":p.application_revision}}).to_string());
    }
}
/// A project for this smoke's conversations: every agent conversation belongs to a project
/// or a thread.
async fn project(state: &AppState, org: Uuid, actor: Uuid) -> anyhow::Result<Uuid> {
    let project = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Affinity',$3)")
        .bind(project)
        .bind(org)
        .bind(format!("affinity-{project}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(project)
}

/// Exercise an original valid lease with a foreign signed runtime and omitted caller scope.
pub(crate) async fn refuse_foreign_ingress(
    state: &AppState,
    binding: &Value,
    completion: &Value,
) -> anyhow::Result<()> {
    let conversation = c::id(binding, "conversationId")?;
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?;
    let mut tx = state.pool.begin().await?;
    let mut foreign = conversation_in_tx(&mut tx, org, conversation).await?;
    tx.commit().await?;
    foreign.application_revision.push_str("-foreign");
    let before:Value=sqlx::query_scalar("SELECT jsonb_build_object('state',state,'receipt',receipt,'leaseId',lease_id) FROM intelligence_events WHERE id=$1").bind(c::id(completion,"id")?).fetch_one(&state.pool).await?;
    let mut omitted = binding.clone();
    omitted.as_object_mut().unwrap().remove("conversationId");
    assert_eq!(
        request(state, "channel.bind", omitted, Some(&foreign))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(state, "event.complete", completion.clone(), Some(&foreign))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    let after:Value=sqlx::query_scalar("SELECT jsonb_build_object('state',state,'receipt',receipt,'leaseId',lease_id) FROM intelligence_events WHERE id=$1").bind(c::id(completion,"id")?).fetch_one(&state.pool).await?;
    assert_eq!(
        before, after,
        "Foreign owner cannot settle or rebind original ingress lease"
    );
    Ok(())
}

/// A historical DNS-frozen row and its canonical public owner coexist without retargeting history.
pub(crate) async fn legacy_dns(state: &AppState, org: Uuid, actor: Uuid) -> anyhow::Result<()> {
    let original = studio_core::env::var("STUDIO_ORGANIZATION_EXECUTION_JSON")?;
    let canonical = Profile {
        runtime_url: "http://127.0.0.1:18131/".into(),
        application_id: "system-agent".into(),
        application_revision: "legacy-linux-owner".into(),
        tenant_id: "legacy-tenant".into(),
        project_id: "legacy-project".into(),
    };
    let legacy = Profile {
        runtime_url: "http://discover.system.svc.cluster.local:17510/".into(),
        ..canonical.clone()
    };
    configure(org, &legacy);
    let project = project(state, org, actor).await?;
    let conversation = crate::integrations::conversations::ensure_isolated(
        state,
        actor,
        org,
        None,
        Some(project),
        "legacy-dns-frozen",
    )
    .await?;
    sqlx::query("UPDATE agent_conversations SET harness_session_id='legacy-session' WHERE id=$1")
        .bind(conversation)
        .execute(&state.pool)
        .await?;
    unsafe {
        std::env::set_var(
            "STUDIO_RUNTIME_OWNER_ALIASES_JSON",
            json!([{"organizationId":org,"profile":legacy,"canonicalOwner":canonical.owner()?}])
                .to_string(),
        );
    }
    configure(org, &canonical); // Only the historical DB row retains the former rendered DNS identity.
    let envelope = json!({"scope":{"organizationId":org,"actorId":actor,"conversationId":conversation,"sessionId":"legacy-session"},"resourceId":conversation,"producer":"system-agent:committed-runtime","operationId":"legacy-dns-observation","direction":"observe","kind":"session.failed","payload":{"sessionId":"legacy-session","eventId":"legacy-dns-observation","eventType":"session.failed"}});
    let (status, data) = request(state, "event.enqueue", envelope, Some(&canonical)).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the original canonical owner must deliver a metadata-only historical observation: {data}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT runtime_url FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&state.pool)
            .await?,
        legacy.runtime_url,
        "compatibility must never rewrite stored owner identity"
    );

    // The same revision can have both historical DNS and new canonical rows.
    configure(org, &canonical);
    let fresh = crate::integrations::conversations::ensure_isolated(
        state,
        actor,
        org,
        None,
        Some(project),
        "canonical-same-revision",
    )
    .await?;
    let args = json!({"_runtimeOwner":canonical.owner()?});
    assert!(require_conversation(state, &args, fresh).await.is_ok());
    // The actual configured HTTP client uses that same profile equivalence for transport,
    // while its signed assertion continues carrying the frozen conversation namespace/revision.
    let original_harness = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    let original_mode = studio_core::env::var("STUDIO_LOCAL_MODE").ok();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1/");
        std::env::set_var("STUDIO_LOCAL_MODE", "loopback-compose");
    }
    let frozen =
        crate::integrations::conversations::load(state, actor, conversation, "read").await?;
    let current_client = clients::Clients::configured(org)?;
    let current_request = current_client
        .conversation_request(
            reqwest::Method::GET,
            &["sessions", "legacy-session", "history"],
            &frozen,
            actor,
            None,
        )?
        .build()?;
    assert_eq!(
        current_request.url().as_str(),
        "http://discover.system.svc.cluster.local:17510/sessions/legacy-session/history"
    );
    let saved_aliases = studio_core::env::var("STUDIO_RUNTIME_OWNER_ALIASES_JSON")?;
    unsafe {
        std::env::set_var("STUDIO_RUNTIME_OWNER_ALIASES_JSON", "[]");
        std::env::set_var("STUDIO_LOCAL_MODE", "0");
    }
    let fresh_row = crate::integrations::conversations::load(state, actor, fresh, "read").await?;
    let host_client = clients::Clients::configured(org)?;
    let host_request = host_client
        .conversation_request(reqwest::Method::GET, &["sessions"], &fresh_row, actor, None)?
        .build()?;
    assert_eq!(
        host_request.url().as_str(),
        "http://127.0.0.1:18131/sessions",
        "an explicit empty compatibility setting does not activate Docker topology for a host process"
    );
    unsafe {
        std::env::set_var("STUDIO_RUNTIME_OWNER_ALIASES_JSON", saved_aliases);
        std::env::set_var("STUDIO_LOCAL_MODE", "loopback-compose");
    }
    let next = Profile {
        runtime_url: "http://127.0.0.1:18132/".into(),
        application_revision: "source:next-current".into(),
        ..canonical.clone()
    };
    configure(org, &next);
    let retained_client = clients::Clients::configured(org)?;
    let retained_request = retained_client
        .conversation_request(
            reqwest::Method::GET,
            &["sessions", "legacy-session", "history"],
            &frozen,
            actor,
            None,
        )?
        .build()?;
    assert_eq!(
        retained_request.url().as_str(),
        "http://host.docker.internal:18131/sessions/legacy-session/history"
    );
    configure(org, &canonical);
    unsafe {
        match original_harness {
            Some(raw) => std::env::set_var("STUDIO_HARNESS_URL", raw),
            None => std::env::remove_var("STUDIO_HARNESS_URL"),
        };
    }
    unsafe {
        match original_mode {
            Some(mode) => std::env::set_var("STUDIO_LOCAL_MODE", mode),
            None => std::env::remove_var("STUDIO_LOCAL_MODE"),
        };
    }
    let wrong = Profile {
        application_revision: "new-current-revision".into(),
        ..canonical.clone()
    };
    assert!(matches!(
        require_conversation(
            state,
            &json!({"_runtimeOwner":wrong.owner()?}),
            conversation
        )
        .await,
        Err(AppError::Forbidden)
    ));
    for (index, foreign) in [
        Profile {
            tenant_id: "foreign-tenant".into(),
            ..legacy.clone()
        },
        Profile {
            project_id: "foreign-project".into(),
            ..legacy.clone()
        },
        Profile {
            application_revision: "foreign-revision".into(),
            ..legacy.clone()
        },
    ]
    .iter()
    .enumerate()
    {
        configure(org, foreign);
        let id = crate::integrations::conversations::ensure_isolated(
            state,
            actor,
            org,
            None,
            Some(project),
            &format!("foreign-alias-{index}"),
        )
        .await?;
        configure(org, &canonical);
        assert!(matches!(
            require_conversation(state, &args, id).await,
            Err(AppError::Forbidden)
        ));
    }
    let (owner, legacy_selection) = selection(&args)?;
    let filter = conversation_selector("ac", 1, 2);
    let selected: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT ac.id FROM agent_conversations ac WHERE {filter}"
    ))
    .bind(owner)
    .bind(legacy_selection)
    .fetch_all(&state.pool)
    .await?;
    assert_eq!(
        selected.len(),
        2,
        "SQL selection must admit exactly the legacy and canonical rows, never a foreign revision or namespace"
    );
    assert!(selected.contains(&conversation) && selected.contains(&fresh));
    unsafe {
        std::env::remove_var("STUDIO_RUNTIME_OWNER_ALIASES_JSON");
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", original);
    }
    Ok(())
}
