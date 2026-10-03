//! Replaceable operator-configured embeddings. Models cannot choose destinations or credentials.
use super::*;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use std::{env, time::Duration};

struct Provider {
    id: String,
    model: String,
    url: url::Url,
    secret: String,
}
impl Provider {
    fn configured() -> AppResult<Option<Self>> {
        let Ok(endpoint) = env::var("FOUNDRY_EMBEDDING_URL") else {
            return Ok(None);
        };
        let url = url::Url::parse(&endpoint).map_err(|_| {
            AppError::Unavailable("Embedding provider configuration is invalid.".into())
        })?;
        let host = url.host_str().unwrap_or("");
        let private = host == "localhost"
            || host.ends_with(".svc.cluster.local")
            || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
                std::net::IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
                std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
            });
        let trusted = env::var("FOUNDRY_EMBEDDING_TRUSTED_HOSTS")
            .unwrap_or_default()
            .split(',')
            .any(|allowed| !allowed.trim().is_empty() && allowed.trim() == host);
        if (!private && !(url.scheme() == "https" && trusted))
            || !["http", "https"].contains(&url.scheme())
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(AppError::Unavailable(
                "Embedding provider must be private or explicitly trusted HTTPS.".into(),
            ));
        }
        let required = |name: &str, max: usize| -> AppResult<String> {
            let value = env::var(name).map_err(|_| {
                AppError::Unavailable("Embedding provider is not fully configured.".into())
            })?;
            if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
                return Err(AppError::Unavailable(
                    "Embedding provider configuration is invalid.".into(),
                ));
            }
            Ok(value)
        };
        let secret = required("FOUNDRY_EMBEDDING_SECRET", 4096)?;
        if secret.len() < 32 {
            return Err(AppError::Unavailable(
                "Embedding provider secret must be configured separately.".into(),
            ));
        }
        Ok(Some(Self {
            id: required("FOUNDRY_EMBEDDING_PROVIDER", 80)?,
            model: required("FOUNDRY_EMBEDDING_MODEL", 128)?,
            url,
            secret,
        }))
    }
    async fn embed(&self, input: &str, operation: Option<&str>) -> AppResult<String> {
        let bounded: String = input.chars().take(6000).collect();
        if bounded.trim().is_empty() {
            return Err(AppError::Invalid("Embedding input is empty.".into()));
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(anyhow::Error::from)?;
        let mut request=client.post(self.url.clone()).bearer_auth(&self.secret).json(&json!({"model":self.model,"input":bounded,"encoding_format":"float","dimensions":1536}));
        if let Some(operation) = operation {
            request = request.header(
                "Idempotency-Key",
                hex::encode(Sha256::digest(operation.as_bytes())),
            );
        }
        let response = request
            .send()
            .await
            .map_err(|_| AppError::Unavailable("Embedding provider is unavailable.".into()))?;
        if !response.status().is_success() {
            return Err(AppError::Unavailable(
                "Embedding provider is unavailable.".into(),
            ));
        }
        if response.content_length().is_some_and(|v| v > 131072) {
            return Err(AppError::Unavailable(
                "Embedding response is too large.".into(),
            ));
        }
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|_| AppError::Unavailable("Embedding response was interrupted.".into()))?;
            if bytes.len() + chunk.len() > 131072 {
                return Err(AppError::Unavailable(
                    "Embedding response is too large.".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let result: Value = serde_json::from_slice(&bytes)
            .map_err(|_| AppError::Unavailable("Embedding response is invalid.".into()))?;
        let vector = result["data"][0]["embedding"]
            .as_array()
            .ok_or_else(|| AppError::Unavailable("Embedding response is invalid.".into()))?;
        if vector.len() != 1536 {
            return Err(AppError::Unavailable(
                "Embedding dimensions do not match the configured index.".into(),
            ));
        }
        let values: Option<Vec<f64>> = vector.iter().map(Value::as_f64).collect();
        let values =
            values.ok_or_else(|| AppError::Unavailable("Embedding response is invalid.".into()))?;
        if values.iter().any(|v| !v.is_finite() || v.abs() > 1e6)
            || values.iter().all(|v| *v == 0.0)
        {
            return Err(AppError::Unavailable(
                "Embedding response is invalid.".into(),
            ));
        }
        serde_json::to_string(&values).map_err(|e| AppError::Internal(e.into()))
    }
}
async fn vector_schema(tx: &mut Transaction<'_, Postgres>) -> AppResult<Option<String>> {
    let schema:Option<String>=sqlx::query_scalar("SELECT n.nspname FROM pg_extension e JOIN pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='vector' AND to_regclass('intelligence_embeddings') IS NOT NULL AND EXISTS(SELECT 1 FROM information_schema.columns WHERE table_name='intelligence_embeddings' AND column_name='input_digest')").fetch_optional(&mut **tx).await?;
    Ok(schema.map(|v| format!("\"{}\"", v.replace('"', "\"\""))))
}
pub(super) async fn index(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let resource = id(&args, "id")?;
    let operation = text(&args, "operationId", 200)?;
    let mut tx = state.pool.begin().await?;
    guard(state, &mut tx, ctx, resource, "edit", false).await?;
    if !source_visible(state, &mut tx, ctx, resource).await? {
        return Err(AppError::Forbidden);
    }
    let record = project(&mut tx, resource).await?;
    if record["kind"] != "knowledge" {
        return Err(AppError::NotFound);
    }
    // A complete receipt is inspected before optional provider availability and outbound I/O.
    let replay=sqlx::query("SELECT kind,payload_hash,result FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(ctx.organization_id).bind(ctx.actor_id).bind(&operation).fetch_optional(&mut *tx).await?;
    if let Some(replay) = replay {
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(&args).map_err(anyhow::Error::from)?,
        ));
        if replay.get::<String, _>("kind") != "knowledge.index"
            || replay.get::<String, _>("payload_hash") != hash
        {
            return Err(AppError::Conflict(
                "This operation ID was used with different content.".into(),
            ));
        }
        if let Some(result) = replay.get::<Option<Value>, _>("result") {
            tx.commit().await?;
            return Ok(result);
        }
    }
    expected(&mut tx, resource, &args).await?;
    let provider = Provider::configured()?.ok_or_else(|| {
        AppError::Unavailable(
            "Semantic indexing is not configured; lexical search is available.".into(),
        )
    })?;
    let schema = vector_schema(&mut tx).await?.ok_or_else(|| {
        AppError::Unavailable("Vector indexing is unavailable; lexical search is available.".into())
    })?;
    let version = record["version"].as_i64().ok_or(AppError::NotFound)?;
    let input = format!(
        "{}\n{}",
        record["title"].as_str().unwrap_or(""),
        record["body"].as_str().unwrap_or("")
    );
    tx.commit().await?;
    let vector = provider.embed(&input, Some(&operation)).await?;
    // No policy lock is held across I/O. Recheck actor, destination, lineage and version atomically.
    let mut tx = state.pool.begin().await?;
    guard(state, &mut tx, ctx, resource, "edit", false).await?;
    if !source_visible(state, &mut tx, ctx, resource).await? {
        return Err(AppError::Forbidden);
    }
    expected(&mut tx, resource, &args).await?;
    if let Some(replay) = receipt(&mut tx, ctx, "knowledge.index", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    let embedded_input: String = input.chars().take(6000).collect();
    let digest = hex::encode(Sha256::digest(embedded_input.as_bytes()));
    let sql = format!(
        "INSERT INTO intelligence_embeddings(resource_id,source_version,provider,model,embedding,input_digest,indexed_by,indexed_at) VALUES($1,$2,$3,$4,$5::text::{schema}.vector,$6,$7,now()) ON CONFLICT(resource_id,provider,model) DO UPDATE SET source_version=EXCLUDED.source_version,embedding=EXCLUDED.embedding,input_digest=EXCLUDED.input_digest,indexed_by=EXCLUDED.indexed_by,indexed_at=EXCLUDED.indexed_at"
    );
    sqlx::query(&sql)
        .bind(resource)
        .bind(version)
        .bind(&provider.id)
        .bind(&provider.model)
        .bind(vector)
        .bind(&digest)
        .bind(ctx.actor_id)
        .execute(&mut *tx)
        .await?;
    let result = json!({"id":resource,"version":version,"indexed":true,"provider":provider.id,"model":provider.model,"dimensions":1536,"inputDigest":digest,"inputCharacters":embedded_input.chars().count()});
    finish(&mut tx, ctx, "knowledge.index", &args, resource, &result).await?;
    tx.commit().await?;
    Ok(result)
}
/// Returns candidate identities only. Actual source text is projected after fresh authorization.
pub(super) async fn candidates(
    state: &AppState,
    ctx: &ExecutionContext,
    query: &str,
) -> AppResult<Option<Vec<Uuid>>> {
    if query.trim().is_empty() {
        return Ok(None);
    }
    let Some(provider) = Provider::configured()? else {
        return Ok(None);
    };
    let mut tx = state.pool.begin().await?;
    guard(
        state,
        &mut tx,
        ctx,
        ctx.resource_id.unwrap_or(ctx.organization_id),
        "read",
        false,
    )
    .await?;
    let Some(schema) = vector_schema(&mut tx).await? else {
        tx.commit().await?;
        return Ok(None);
    };
    tx.commit().await?;
    let vector = provider.embed(query, None).await?;
    let mut tx = state.pool.begin().await?;
    guard(
        state,
        &mut tx,
        ctx,
        ctx.resource_id.unwrap_or(ctx.organization_id),
        "read",
        false,
    )
    .await?;
    // ACL predicates occur in the candidate relation before distance ranking; lineage is then
    // checked for each bounded candidate before any content is added to the context.
    let sql = format!(
        "SELECT e.resource_id FROM intelligence_embeddings e JOIN resources r ON r.id=e.resource_id JOIN intelligence_records k ON k.resource_id=r.id WHERE r.org_id=$1 AND r.kind='knowledge' AND r.version=e.source_version AND e.provider=$2 AND e.model=$3 AND k.tombstoned_at IS NULL AND authz_permission_valid($1,$4,r.id,'read',false,ARRAY[]::uuid[]) AND NOT EXISTS(SELECT 1 FROM unnest($5::uuid[]) actor WHERE NOT authz_permission_valid($1,actor,r.id,'read',false,ARRAY[]::uuid[])) ORDER BY e.embedding OPERATOR({schema}.<=>) $6::text::{schema}.vector,r.id LIMIT 100"
    );
    let ids = sqlx::query_scalar(&sql)
        .bind(ctx.organization_id)
        .bind(provider.id)
        .bind(provider.model)
        .bind(ctx.actor_id)
        .bind(&ctx.audience)
        .bind(vector)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(ids))
}
