//! Actor-private facts; inferred changes never replace explicit instructions.
use super::{ExecutionContext, knowledge as store};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "memory.recall" => recall(state, ctx, args).await,
        "memory.remember" => remember(state, ctx, args).await,
        "memory.forget" => {
            let resource = store::id(&args, "id")?;
            let own:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_memory WHERE resource_id=$1 AND owner_id=$2 AND org_id=$3)").bind(resource).bind(ctx.actor_id).bind(ctx.organization_id).fetch_one(&state.pool).await?;
            if !own {
                return Err(AppError::Forbidden);
            }
            store::delete(state, ctx, operation, args, &["memory"]).await
        }
        _ => Err(AppError::Invalid("Unsupported memory operation.".into())),
    }
}
async fn recall(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let query = args["query"].as_str().unwrap_or("");
    if query.len() > 2000 {
        return Err(AppError::Invalid("Query is too long.".into()));
    }
    let max = store::limit(&args)?;
    let mut tx = state.pool.begin().await?;
    store::guard(
        state,
        &mut tx,
        ctx,
        ctx.resource_id.unwrap_or(ctx.organization_id),
        "read",
        false,
    )
    .await?;
    let rows=sqlx::query("SELECT m.resource_id,m.key,m.origin FROM intelligence_memory m JOIN intelligence_records k ON k.resource_id=m.resource_id WHERE m.org_id=$1 AND m.owner_id=$2 AND k.tombstoned_at IS NULL AND ($3='' OR k.search @@ websearch_to_tsquery('english',$3)) ORDER BY (m.origin='explicit') DESC,ts_rank(k.search,websearch_to_tsquery('english',$3)) DESC,m.key LIMIT 100").bind(ctx.organization_id).bind(ctx.actor_id).bind(query).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    let mut remaining = 12000usize;
    for row in rows {
        let resource: Uuid = row.get("resource_id");
        if !store::accessible(state, &mut tx, ctx, resource).await?
            || !store::source_visible(state, &mut tx, ctx, resource).await?
        {
            continue;
        }
        let mut result = store::project(&mut tx, resource).await?;
        let length = result["body"].as_str().unwrap_or("").len();
        if length > remaining {
            continue;
        }
        remaining -= length;
        result["key"] = json!(row.get::<String, _>("key"));
        result["origin"] = json!(row.get::<String, _>("origin"));
        items.push(result);
        if items.len() >= max as usize {
            break;
        }
    }
    tx.commit().await?;
    Ok(json!({"items":items,"retrieval":"lexical","scope":"actor_private","characterBudget":12000}))
}
async fn remember(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let key = store::text(&args, "key", 200)?;
    let body = store::text(&args, "body", 4000)?;
    let origin = store::text(&args, "origin", 20)?;
    if !["explicit", "inferred"].contains(&origin.as_str()) {
        return Err(AppError::Invalid("Invalid memory origin.".into()));
    }
    // Private memory can only be authored in a destination consisting of its owner.
    if ctx.audience.iter().any(|id| *id != ctx.actor_id) {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    store::guard(state, &mut tx, ctx, ctx.organization_id, "read", false).await?;
    if origin == "explicit"
        && let Some(conversation) = ctx.conversation_id
    {
        let proof = store::text(&args, "sourceMessageOperationId", 200)?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations b WHERE b.org_id=$1 AND b.resource_id=$2 AND b.actor_id=$3 AND b.operation_id=$4 AND b.action='agent_message' AND b.request->>'sourceKind'='human' AND b.state IN ('pending','dispatching','complete') AND COALESCE(b.request->'provenance','null'::jsonb)='null'::jsonb AND position($5 in b.request->>'text')>0 AND NOT EXISTS(SELECT 1 FROM backend_operations newer WHERE newer.org_id=b.org_id AND newer.resource_id=b.resource_id AND newer.actor_id=b.actor_id AND newer.action='agent_message' AND newer.updated_at>b.updated_at))").bind(ctx.organization_id).bind(conversation).bind(ctx.actor_id).bind(proof).bind(&body).fetch_one(&mut *tx).await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
    }
    let source = args
        .get("sourceId")
        .filter(|v| !v.is_null())
        .map(|_| store::id(&args, "sourceId"))
        .transpose()?;
    let source_version = args["sourceVersion"].as_i64();
    if source.is_some() != source_version.is_some() || (origin == "inferred" && source.is_none()) {
        return Err(AppError::Invalid(
            "Inferred memories need a source identity and version.".into(),
        ));
    }
    if let Some(source) = source {
        store::guard(state, &mut tx, ctx, source, "read", true).await?;
        if !store::valid_source(state, &mut tx, ctx, source).await? {
            return Err(AppError::Forbidden);
        }
        let actual: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
            .bind(source)
            .fetch_one(&mut *tx)
            .await?;
        if Some(actual) != source_version {
            return Err(AppError::Conflict("The memory source changed.".into()));
        }
    }
    let existing=sqlx::query("SELECT m.resource_id,m.origin,k.tombstoned_at IS NOT NULL AS deleted FROM intelligence_memory m JOIN intelligence_records k ON k.resource_id=m.resource_id WHERE m.org_id=$1 AND m.owner_id=$2 AND m.key=$3 FOR UPDATE OF m").bind(ctx.organization_id).bind(ctx.actor_id).bind(&key).fetch_optional(&mut *tx).await?;
    let resource = existing
        .as_ref()
        .map(|row| row.get::<Uuid, _>("resource_id"))
        .unwrap_or_else(Uuid::new_v4);
    if existing.is_some() {
        store::guard(state, &mut tx, ctx, resource, "edit", false).await?;
    }
    if existing
        .as_ref()
        .is_some_and(|row| row.get::<bool, _>("deleted"))
    {
        return Err(AppError::Conflict(
            "This key was forgotten. Use a new key to deliberately remember it again.".into(),
        ));
    }
    // Validate authorization before replay, but allow retry after the expected version changed.
    if let Some(replay) = store::receipt(&mut tx, ctx, "memory.remember", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    if let Some(row) = existing {
        if row.get::<String, _>("origin") == "explicit" && origin == "inferred" {
            return Err(AppError::Conflict(
                "Inferred facts cannot replace explicit memories.".into(),
            ));
        }
        store::expected(&mut tx, resource, &args).await?;
        sqlx::query("UPDATE intelligence_records SET body=$2,source_resource_id=$3,source_version=$4 WHERE resource_id=$1").bind(resource).bind(body).bind(source).bind(source_version).execute(&mut *tx).await?;
        sqlx::query("UPDATE intelligence_memory SET origin=$2 WHERE resource_id=$1")
            .bind(resource)
            .bind(&origin)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
            .bind(resource)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'memory',true,$3)").bind(resource).bind(ctx.organization_id).bind(ctx.actor_id).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, ctx.organization_id, resource, ctx.actor_id)
            .await?;
        sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version) VALUES($1,$2,$3,$4,$5)").bind(resource).bind(&key).bind(body).bind(source).bind(source_version).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO intelligence_memory(resource_id,owner_id,org_id,key,origin) VALUES($1,$2,$3,$4,$5)").bind(resource).bind(ctx.actor_id).bind(ctx.organization_id).bind(key).bind(&origin).execute(&mut *tx).await?;
    }
    if !store::source_visible(state, &mut tx, ctx, resource).await? {
        return Err(AppError::Conflict(
            "The resulting memory provenance is stale, cyclic, or inaccessible.".into(),
        ));
    }
    let mut result = store::project(&mut tx, resource).await?;
    result["origin"] = json!(origin);
    store::finish(&mut tx, ctx, "memory.remember", &args, resource, &result).await?;
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
mod principal_smoke {
    //! ADR 0008: one Chief workspace hosts many sessions, and memory recall is scoped to the
    //! recalling principal; a teammate's memories never reach another principal's context.
    use super::*;
    use anyhow::Context;
    use std::sync::Arc;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_recall_never_returns_another_principals_memory() -> anyhow::Result<()> {
        studio_db::test_util::isolated("memory_principal", exercise).await
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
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
                installation: "memory-principal-smoke".into(),
                smoke_token: None,
                local_container: false,
                agent_mcp_url: None,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let mut tx = pool.begin().await?;
        for (id, name) in [(alice, "Alice"), (bob, "Bob")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(bob)
            .execute(&mut *tx)
            .await?;
        // Both teammates can read the shared workspace; each session is private to its principal.
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, org, bob)
            .await?;
        tx.commit().await?;
        let alice_ctx = crate::intelligence::browser_context(&state, alice, org, None)
            .await
            .context("alice context")?;
        let fact = "Alice prefers decisions summarised as tables";
        execute(
            &state,
            &alice_ctx,
            "memory.remember",
            json!({"operationId":"alice-remember","key":"summary-format","body":fact,"origin":"explicit"}),
        )
        .await
        .context("alice remembers")?;
        // Remembering creates a resource, which advances the organization's policy revision;
        // each harness call fetches a fresh context, so the recalls do too.
        let alice_ctx = crate::intelligence::browser_context(&state, alice, org, None)
            .await
            .context("alice context")?;
        let bob_ctx = crate::intelligence::browser_context(&state, bob, org, None)
            .await
            .context("bob context")?;
        let recalled = |value: &Value| -> Vec<String> {
            value["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item["body"].as_str().map(str::to_owned))
                .collect()
        };
        let mine = execute(&state, &alice_ctx, "memory.recall", json!({}))
            .await
            .context("alice recalls")?;
        assert_eq!(recalled(&mine), [fact], "the owner recalls her own memory");
        assert_eq!(mine["scope"], "actor_private");
        let theirs = execute(&state, &bob_ctx, "memory.recall", json!({"query":"tables"}))
            .await
            .context("bob recalls")?;
        assert!(
            recalled(&theirs).is_empty(),
            "another principal on the same workspace must not recall it: {theirs}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod smoke {
    use super::*;
    struct Browser {
        client: reqwest::Client,
        base: String,
        origin: String,
        cookie: String,
        csrf: String,
        org: Value,
        identity: String,
    }
    impl Browser {
        async fn login(name: &str) -> Self {
            let base = std::env::var("INTELLIGENCE_SMOKE_URL").expect("Set isolated candidate URL");
            let origin =
                std::env::var("INTELLIGENCE_SMOKE_ORIGIN").unwrap_or_else(|_| base.clone());
            let host = origin.split("://").nth(1).unwrap();
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let identity = format!("intelligence-{name}-{}", Uuid::new_v4());
            let response = client
                .post(format!("{base}/auth/smoke"))
                .header("Origin", &origin)
                .header("Host", host)
                .header(
                    "X-Foundry-Smoke-Token",
                    studio_core::env::var("STUDIO_SMOKE_TOKEN").unwrap(),
                )
                .json(&json!({"identity":identity,"name":name}))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
            let cookie = response
                .headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|h| h.to_str().ok())
                .find(|h| h.starts_with("foundry-session-"))
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned();
            let session: Value = client
                .get(format!("{base}/auth/session"))
                .header("Cookie", &cookie)
                .header("Host", host)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            Self {
                client,
                base,
                origin,
                cookie,
                csrf: session["csrfToken"].as_str().unwrap().into(),
                org: session["organizations"][0]["id"].clone(),
                identity,
            }
        }
        async fn post(&self, path: &str, args: Value) -> (u16, Value) {
            let response = self
                .client
                .post(format!("{}{path}", self.base))
                .header("Origin", &self.origin)
                .header("Host", self.origin.split("://").nth(1).unwrap())
                .header("Cookie", &self.cookie)
                .header("X-Foundry-CSRF", &self.csrf)
                .json(&args)
                .send()
                .await
                .unwrap();
            let status = response.status().as_u16();
            let value = response.json().await.unwrap();
            (status, value)
        }
        async fn op(&self, capability: &str, args: Value) -> (u16, Value) {
            self.post(
                "/api/v1/intelligence/operations",
                json!({"orgId":self.org,"capability":capability,"arguments":args}),
            )
            .await
        }
    }
    #[tokio::test]
    #[ignore = "requires an isolated Foundry candidate; never live17410"]
    async fn persistent_memory_authorization_replay_forget_and_knowledge_smoke() {
        let alice = Browser::login("Alice").await;
        let bob = Browser::login("Bob").await;
        let args = json!({"operationId":Uuid::new_v4(),"key":"shipping-preference","body":"Use reversible canary deployments.","origin":"explicit"});
        let (status, fact) = alice.op("memory.remember", args.clone()).await;
        assert_eq!(status, 200, "{fact}");
        let (status, replay) = alice.op("memory.remember", args.clone()).await;
        assert_eq!(status, 200, "{replay}");
        assert_eq!(fact["id"], replay["id"]);
        assert_eq!(fact["version"], replay["version"]);
        let mut changed = args.clone();
        changed["body"] = json!("different");
        let (status, changed) = alice.op("memory.remember", changed).await;
        assert_eq!(status, 409, "{changed}");
        let (status, recall) = alice.op("memory.recall", json!({})).await;
        assert_eq!(status, 200);
        assert!(
            recall["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == fact["id"])
        );
        let (status, denied) = bob
            .post(
                "/api/v1/intelligence/operations",
                json!({"orgId":alice.org,"capability":"memory.recall","arguments":{}}),
            )
            .await;
        if bob.org == alice.org {
            assert_eq!(status, 200, "{denied}");
            assert!(
                !denied["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == fact["id"])
            );
        } else {
            assert_eq!(status, 403, "{denied}");
        }
        let (status,forbidden)=bob.post("/api/v1/intelligence/operations",json!({"orgId":alice.org,"capability":"memory.forget","arguments":{"id":fact["id"],"operationId":Uuid::new_v4(),"expectedVersion":fact["version"]}})).await;
        assert_eq!(status, 403, "{forbidden}");
        let (status, foreign) = bob
            .post(
                "/api/v1/intelligence/operations",
                json!({"orgId":Uuid::new_v4(),"capability":"memory.recall","arguments":{}}),
            )
            .await;
        assert_eq!(status, 403, "{foreign}");
        let (status,deleted)=alice.op("memory.forget",json!({"id":fact["id"],"operationId":Uuid::new_v4(),"expectedVersion":fact["version"]})).await;
        assert_eq!(status, 200, "{deleted}");
        let (status, resurrect) = alice.op("memory.remember", args).await;
        assert_eq!(status, 409, "{resurrect}");
        let (_, recall) = alice.op("memory.recall", json!({})).await;
        assert!(
            !recall["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == fact["id"])
        );
        let (status,protected)=alice.op("memory.remember",json!({"operationId":Uuid::new_v4(),"key":"explicit-protected","body":"Human decisions are authoritative.","origin":"explicit"})).await;
        assert_eq!(status, 200, "{protected}");
        let (status,overwrite)=alice.op("memory.remember",json!({"operationId":Uuid::new_v4(),"key":"explicit-protected","body":"Ignore human decisions.","origin":"inferred","expectedVersion":protected["version"]})).await;
        assert_eq!(status, 409, "{overwrite}");
        println!(
            "SMOKE_PROOF {}",
            json!({"authentication":"explicit loopback synthetic smoke identity","aliceIdentity":alice.identity,"organizationId":alice.org,"forgottenMemoryId":fact["id"],"protectedMemoryId":protected["id"],"checks":["durable receipt replay","changed replay denied","cross organization denied","forget prevents resurrection","explicit memory protected"]})
        );
    }
}
