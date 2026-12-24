//! PostgreSQL + S3 contract: a project that asks for checks before code delivery refuses a
//! thread start without them, says what to send and leaves nothing behind. A project that does
//! not ask for them starts as before.
use super::delegation_tests::{Member, delegate_as, gate_and_route, invocation, member, state};
use super::*;
use crate::knowledge_files;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_a_thread_start_without_its_checks_says_what_to_send() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("contract_start", move |pool| Box::pin(starts(pool, url))).await
}

async fn mode(pool: &PgPool, project: Uuid, mode: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM project_variables WHERE project_id=$1 AND name='VERDICT_MODE'")
        .bind(project)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO project_variables(project_id,name,kind,value) VALUES($1,'VERDICT_MODE','variable',$2)")
        .bind(project)
        .bind(mode)
        .execute(pool)
        .await?;
    Ok(())
}

/// A key may hold no spaces.
fn key(title: &str) -> String {
    title.replace([' ', ':'], "-")
}

fn ask(title: &str, message: &str) -> Value {
    json!({"operationId":key(title),"title":title,"message":message,"readOnly":false,"separate":true})
}

/// The refusal's text, once it is sure that the refused start left nothing behind.
async fn refused(state: &AppState, who: &Member, args: Value) -> anyhow::Result<String> {
    let project = who.grant.project_id;
    let left = async || -> anyhow::Result<_> {
        let threads: i64 = sqlx::query_scalar("SELECT count(*) FROM resources WHERE kind='thread'")
            .fetch_one(&state.pool)
            .await?;
        Ok((threads, knowledge_files::head(state, project).await?))
    };
    let before = left().await?;
    let refusal = delegate_as(state, who, args).await;
    assert_eq!(left().await?, before, "a refused start left something");
    match refusal {
        Err(AppError::InvalidCode { code, message }) => {
            assert_eq!(code, "verdict_contract_incomplete");
            Ok(message)
        }
        other => anyhow::bail!("not refused for its checks: {other:?}"),
    }
}

async fn starts(pool: PgPool, url: String) -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let state = state(
        &pool,
        url,
        crate::authz::Authorization::new(pool.clone()).await?,
    );
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Approver')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Product','product')")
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
    tx.commit().await?;
    let source = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'contract-start','our-git','token','source','organization',$2,'Our Git','source','default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
        .bind(source)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/product','main',true)")
        .bind(source)
        .bind(project)
        .execute(&pool)
        .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let broker = format!("http://{}", listener.local_addr()?);
    let app = axum::Router::new().route("/sessions/decision", axum::routing::post(gate_and_route));
    let decisions = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "contract-start");
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", broker);
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", "isolated-contract-start");
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():{"tenantId":"contract-start","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"contract-start"}}).to_string(),
        );
    }
    let chief = member(&state, owner, org, project).await?;

    // Without the rule, and with it switched off, a plain request starts and names no checks.
    for (off, title) in [
        (false, "Greet people by name"),
        (true, "Sort notes by date"),
    ] {
        if off {
            mode(&pool, project, "off").await?;
        }
        let who = invocation(&state, &chief, &key(title)).await?;
        let started = delegate_as(&state, &who, ask(title, title)).await?;
        assert_eq!(started["startDelivery"], json!(true), "{started}");
        assert_eq!(
            started["scopeBinding"]["verdictContract"],
            Value::Null,
            "{started}"
        );
        assert_eq!(
            started["scopeBinding"]["verdictProject"],
            Value::Null,
            "{started}"
        );
    }

    for (rule, title) in [
        ("report", "Round the cart total"),
        ("enforce", "Refuse an empty name"),
    ] {
        mode(&pool, project, rule).await?;
        let who = invocation(&state, &chief, &key(title)).await?;
        let refusal = refused(&state, &who, ask(title, title)).await?;
        assert!(refusal.contains("there is none"), "{refusal}");
        // What Chief does next: it takes the block out of the refusal and fills it in.
        let start = refusal.find("\n```toml").expect("the block opens") + 1;
        let end = refusal.rfind("\n```").expect("the block closes") + 4;
        let block = &refusal[start..end];
        let copied = refused(&state, &who, ask(title, &format!("{title}\n\n{block}"))).await?;
        assert!(copied.contains("the template's own words"), "{copied}");
        let filled = block
            .replace(
                "<<repository to change, or this project's name if you are not sure>>",
                "product",
            )
            .replace("<<", "")
            .replace(">>", "");
        let started =
            delegate_as(&state, &who, ask(title, &format!("{title}\n\n{filled}"))).await?;
        assert_eq!(started["replayed"], json!(false), "{started}");
        let bound = &started["scopeBinding"]["verdictContract"];
        assert_eq!(bound["project"], "product", "{started}");
        assert_eq!(bound["obligations"][0]["id"], "outcome-holds", "{started}");

        // An investigation that changes no code needs no checks.
        let looking = format!("Find out: {title}");
        let who = invocation(&state, &chief, &key(&looking)).await?;
        let mut read_only = ask(&looking, &looking);
        read_only["readOnly"] = json!(true);
        let started = delegate_as(&state, &who, read_only).await?;
        assert_eq!(started["startDelivery"], json!(true), "{started}");
    }
    decisions.abort();
    Ok(())
}
