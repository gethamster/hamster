//! The telemetry scope admits a signed claim only for the conversation, organisation and
//! current session it names, so a batch can never be stamped with someone else's scope.
use super::{Claims, native_telemetry_scope};
use crate::AppState;
use crate::error::AppError;
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness or model calls"]
async fn postgres_telemetry_scope_admits_only_the_callers_own_conversation() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("telemetry_scope", exercise).await
}

fn claims(org: Uuid, conversation: Uuid, actor: Uuid, session: &str) -> Claims {
    Claims {
        organization_id: org,
        conversation_id: conversation,
        actor_id: actor,
        turn_id: None,
        session_id: session.into(),
        external_grant_id: None,
        root_session_id: None,
        parent_session_id: None,
        parent_call_id: None,
        specialist: None,
    }
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let state = AppState {
        pool: pool.clone(),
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
            installation: "telemetry-scope".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (alice, mallory) = (Uuid::new_v4(), Uuid::new_v4());
    let (project, theirs) = (Uuid::new_v4(), Uuid::new_v4());
    let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (actor, name) in [(alice, "Alice"), (mallory, "Mallory")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(actor)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    // The bootstrap names the installation's one workspace; the other organisation is separate.
    let other_org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other','other')")
        .bind(other_org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(other_org)
        .bind(mallory)
        .execute(&mut *tx)
        .await?;
    assert_ne!(org, other_org);
    for (id, owner, creator, name) in [
        (project, org, alice, "mine"),
        (theirs, other_org, mallory, "theirs"),
    ] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(owner)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(id).bind(owner).bind(creator).execute(&mut *tx).await?;
    }
    for (id, owner, in_project, creator, session) in [
        (mine, org, project, alice, "alice-1"),
        (other, other_org, theirs, mallory, "mallory-1"),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
            .bind(id).bind(owner).bind(in_project).bind(creator).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,$5,$6,'system-agent','tenant','profile','http://127.0.0.1:9','rev')")
            .bind(id).bind(owner).bind(in_project).bind(creator).bind(format!("telemetry-{session}")).bind(session)
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;

    let scope =
        native_telemetry_scope(&state, &claims(org, mine, alice, "alice-1"), false, None).await?;
    assert_eq!(scope.organization_id, org);
    assert_eq!(scope.project_id, Some(project));
    assert_eq!(scope.conversation_id, Some(mine));

    let refused = |claims: Claims| {
        let state = state.clone();
        async move {
            let result = native_telemetry_scope(&state, &claims, false, None).await;
            assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
        }
    };
    // Another organisation's conversation, named with the caller's own organisation.
    refused(claims(org, other, alice, "mallory-1")).await;
    // The caller's conversation, claimed under another organisation.
    refused(claims(other_org, mine, mallory, "alice-1")).await;
    // A session that is not the conversation's current one.
    refused(claims(org, mine, alice, "mallory-1")).await;
    refused(claims(org, mine, alice, "alice-0")).await;
    // A child session, a parent call or another agent.
    let mut child = claims(org, mine, alice, "alice-1");
    child.root_session_id = Some("alice-0".into());
    refused(child).await;
    let mut parent = claims(org, mine, alice, "alice-1");
    parent.parent_session_id = Some("alice-0".into());
    refused(parent).await;
    let mut specialist = claims(org, mine, alice, "alice-1");
    specialist.specialist = Some("reviewer".into());
    refused(specialist).await;
    // A grant that does not exist.
    let mut grant = claims(org, mine, alice, "alice-1");
    grant.external_grant_id = Some(Uuid::new_v4());
    assert!(
        native_telemetry_scope(&state, &grant, false, None)
            .await
            .is_err()
    );
    Ok(())
}
