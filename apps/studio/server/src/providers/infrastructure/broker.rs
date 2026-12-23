//! Releases owns assignments. Studio holds only the signed work and bounded transfer
//! chunks. A Mac can neither advance an assignment nor select another runner's job.
use super::*;
use axum::routing::post;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::{
    rand::SystemRandom,
    signature::{self, KeyPair},
};
use sha2::Sha384;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeMap;

type Tx<'a> = Transaction<'a, Postgres>;
const CHUNK: i64 = 524_288;
const LIMIT: i64 = 2 * 1024 * 1024 * 1024;
/// How often one build is handed to its Mac: the first time and two more after the Mac lost it.
const ATTEMPTS: i64 = 3;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/internal/managed-releases/{tenant}/{project}/runner",
            post(controller),
        )
        .route("/api/v1/build-runners/jobs", post(machine))
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
}

#[derive(sqlx::FromRow)]
struct Grant {
    id: Uuid,
    public_key: Vec<u8>,
    platform: String,
    revision: String,
    free: bool,
}

// Lock the registration, session and project grant when making a decision. Busy
// sessions stay visible for renewals, but cannot accept another operation. A build
// without its controller for ten minutes, or given up after ATTEMPTS, frees the Mac.
fn grants(rest: &str) -> String {
    format!(
        "
    SELECT r.id,r.public_key,r.platform,
           concat(r.xmin::text,'-',g.xmin::text) AS revision,
           (s.free_slots>0 AND s.free_disk_bytes>=4294967296 AND s.free_cpu>0
             AND s.free_memory_bytes>0 AND NOT EXISTS (
             SELECT FROM build_runner_jobs j WHERE j.runner_id=r.id AND NOT j.cancelled
             AND NOT j.finished AND j.expires_at>now() AND j.contacted_at>now()-interval '10 minutes'
             AND NOT EXISTS (SELECT FROM build_runner_handouts h
             WHERE h.operation_id=j.operation_id AND h.given>{ATTEMPTS}))) AS free
    FROM build_runners r JOIN build_runner_projects g ON g.runner_id=r.id
    JOIN build_runner_sessions s ON s.runner_id=r.id
    WHERE r.tenant_id=$1 AND g.project_id=$2 AND g.allow_releases
      AND r.state='active' AND r.revoked_at IS NULL AND s.slots>0
      AND s.reported AND s.expires_at>now() AND s.capabilities ? 'native' AND s.last_seen>now()-interval '90 seconds'
      AND r.platform IN ('darwin/arm64','darwin/amd64') {rest}"
    )
}

impl Grant {
    fn binding(&self) -> String {
        format!("runner:{}:{}", self.id, self.revision)
    }

    fn candidate(&self) -> Value {
        json!({"transport":"registered_runner","runner_id":self.id,
            "platforms":[self.platform],"capacity_key":format!("runner:{}",self.id),
            "binding":self.binding(),"public_key":hex::encode(&self.public_key),
            "allow_releases":true,"concurrency":1,"free_slots":i32::from(self.free)})
    }
}

pub(super) async fn candidates(
    pool: &sqlx::PgPool,
    tenant: &str,
    project: Uuid,
) -> AppResult<Vec<Value>> {
    let rows: Vec<Grant> = sqlx::query_as(&grants("ORDER BY r.id"))
        .bind(tenant)
        .bind(project)
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(Grant::candidate).collect())
}

async fn grant(tx: &mut Tx<'_>, project: Uuid, runner: Uuid) -> AppResult<Grant> {
    // Serialize before the snapshot that counts occupied slots.
    sqlx::query("SELECT id FROM build_runners WHERE tenant_id=$1 AND id=$2 FOR UPDATE")
        .bind(tenant()?)
        .bind(runner)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::Forbidden)?;
    sqlx::query_as(&grants("AND r.id=$3 FOR UPDATE OF r,g,s"))
        .bind(tenant()?)
        .bind(project)
        .bind(runner)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::Forbidden)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    build_id: String,
    binding: String,
    operation_id: Uuid,
    expires_at: i64,
    source: String,
    /// The approved commit of each pinned source. The Mac compares its bundle with it.
    sources: Option<BTreeMap<String, String>>,
    request: Request,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Offer {
        manifest: Value,
    },
    Input {
        sha384: String,
        offset: i64,
        data: String,
    },
    Poll,
    Output {
        sha384: String,
        offset: i64,
    },
    Cancel,
}

#[derive(sqlx::FromRow)]
struct Job {
    operation_id: Uuid,
    project_id: Uuid,
    binding: String,
    job: Value,
    signing_key: String,
    expires_at: chrono::DateTime<chrono::Utc>,
    executor: Option<Uuid>,
    result: Option<Value>,
    ready: bool,
    finished: bool,
}

fn field<'a>(value: &'a Value, name: &str) -> AppResult<&'a str> {
    value[name].as_str().ok_or(AppError::Forbidden)
}

fn parse(envelope: &Value) -> AppResult<Value> {
    serde_json::from_str(field(envelope, "payload")?).map_err(|_| AppError::Forbidden)
}

fn sign(payload: &Value) -> AppResult<(Value, String)> {
    // A one-use key signs exactly one assignment. Its public point is obtained
    // independently of the payload through authenticated session discovery.
    let rng = SystemRandom::new();
    let alg = &signature::ECDSA_P384_SHA384_ASN1_SIGNING;
    let failed = |_| {
        AppError::Unavailable("Studio could not sign the build. Try again in a few minutes.".into())
    };
    let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).map_err(failed)?;
    let key = signature::EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng)
        .map_err(|_| AppError::Forbidden)?;
    let payload = payload.to_string();
    let sig = key.sign(&rng, payload.as_bytes()).map_err(failed)?;
    Ok((
        json!({"payload":payload,"signature":hex::encode(sig.as_ref())}),
        hex::encode(key.public_key()),
    ))
}

fn verify_result(key: &[u8], job: &Value, result: &Value) -> AppResult<Value> {
    let signature = hex::decode(field(result, "signature")?).map_err(|_| AppError::Forbidden)?;
    signature::UnparsedPublicKey::new(&signature::ECDSA_P384_SHA384_ASN1, key)
        .verify(field(result, "payload")?.as_bytes(), &signature)
        .map_err(|_| AppError::Forbidden)?;
    let signed = parse(result)?;
    if signed["job_sha384"] != hex::encode(Sha384::digest(field(job, "payload")?))
        || signed["execution"]["build_id"] != parse(job)?["build_id"]
    {
        return Err(AppError::Forbidden);
    }
    Ok(signed)
}

type Sizes = BTreeMap<String, i64>;
fn sizes(payload: &Value, output: bool) -> AppResult<Sizes> {
    let mut rows: Vec<&Value> = vec![];
    if output {
        let execution = &payload["execution"];
        let logs = execution["logs"].as_array().ok_or(AppError::Forbidden)?;
        if logs.len() > 65
            || logs
                .iter()
                .any(|l| l["size"].as_i64().is_none_or(|n| n > 4 * 1024 * 1024))
        {
            return Err(AppError::Forbidden);
        }
        rows.extend(logs);
        if execution["outcome"]["status"] == "succeeded" {
            let artifacts = execution["outcome"]["artifacts"]
                .as_array()
                .ok_or(AppError::Forbidden)?;
            if artifacts.len() > 1024 {
                return Err(AppError::Forbidden);
            }
            rows.extend(artifacts);
        }
    } else {
        let files = payload["manifest"]["files"]
            .as_array()
            .ok_or(AppError::Forbidden)?;
        if files.is_empty() || files.len() > 18 || files[0]["name"] != "source.tar" {
            return Err(AppError::Forbidden);
        }
        rows.extend(files);
    }
    let mut sizes = Sizes::new();
    let mut remaining = if output {
        LIMIT + 65 * 4 * 1024 * 1024
    } else {
        LIMIT
    };
    for file in rows {
        let name = field(file, "sha384")?;
        let size = file["size"].as_i64().ok_or(AppError::Forbidden)?;
        if !(0..=remaining).contains(&size)
            || name.len() != 96
            || !name.bytes().all(|b| b.is_ascii_hexdigit())
            || sizes
                .insert(name.to_owned(), size)
                .is_some_and(|old| old != size)
        {
            return Err(AppError::Forbidden);
        }
        remaining -= size;
    }
    Ok(sizes)
}

async fn received(tx: &mut Tx<'_>, id: Uuid, output: bool) -> AppResult<Sizes> {
    let rows:Vec<(String,i64)>=sqlx::query_as("SELECT sha384,sum(octet_length(data)) FROM build_runner_chunks WHERE operation_id=$1 AND output=$2 GROUP BY sha384")
        .bind(id).bind(output).fetch_all(&mut **tx).await?;
    Ok(rows.into_iter().collect())
}

async fn put(
    tx: &mut Tx<'_>,
    job: &Job,
    output: bool,
    digest: &str,
    offset: i64,
    data: &str,
) -> AppResult<()> {
    let envelope = if output {
        job.result.as_ref().ok_or(AppError::Forbidden)?
    } else {
        &job.job
    };
    let expected = sizes(&parse(envelope)?, output)?;
    let size = *expected.get(digest).ok_or(AppError::Forbidden)?;
    let bytes = STANDARD.decode(data).map_err(|_| AppError::Forbidden)?;
    if !(0..size).contains(&offset)
        || offset % CHUNK != 0
        || bytes.len() as i64 != (size - offset).min(CHUNK)
    {
        return Err(AppError::Forbidden);
    }
    let previous: i64 = sqlx::query_scalar("SELECT COALESCE(max(byte_offset)+$4,0) FROM build_runner_chunks WHERE operation_id=$1 AND output=$2 AND sha384=$3")
        .bind(job.operation_id).bind(output).bind(digest).bind(CHUNK).fetch_one(&mut **tx).await?;
    if offset > previous {
        return Err(AppError::Forbidden);
    }
    let changed = sqlx::query("INSERT INTO build_runner_chunks(operation_id,output,sha384,byte_offset,data) VALUES($1,$2,$3,$4,$5)
        ON CONFLICT(operation_id,output,sha384,byte_offset) DO UPDATE SET data=excluded.data
        WHERE build_runner_chunks.data=excluded.data")
        .bind(job.operation_id).bind(output).bind(digest).bind(offset).bind(bytes).execute(&mut **tx).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

async fn get(
    tx: &mut Tx<'_>,
    id: Uuid,
    output: bool,
    digest: &str,
    offset: i64,
) -> AppResult<Value> {
    let data:Vec<u8>=sqlx::query_scalar("SELECT data FROM build_runner_chunks WHERE operation_id=$1 AND output=$2 AND sha384=$3 AND byte_offset=$4")
        .bind(id).bind(output).bind(digest).bind(offset).fetch_optional(&mut **tx).await?.ok_or(AppError::Forbidden)?;
    Ok(json!({"data":STANDARD.encode(data)}))
}

fn complete(expected: &Sizes, got: &Sizes) -> bool {
    expected
        .iter()
        .all(|(d, size)| got.get(d).copied().unwrap_or_default() == *size)
}

async fn controller(
    State(state): State<AppState>,
    Path((tenant_id, backend)): Path<(String, String)>,
    headers: HeaderMap,
    Json(a): Json<Assignment>,
) -> AppResult<Json<Value>> {
    use crate::managed_releases::source_credentials;
    let scope =
        source_credentials::authorize_source_service(&state, &tenant_id, &backend, &headers, false)
            .await?;
    let runner = a
        .binding
        .split(':')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or(AppError::Forbidden)?;
    let expires = chrono::DateTime::from_timestamp(a.expires_at, 0).ok_or(AppError::Forbidden)?;
    let now = chrono::Utc::now();
    if expires <= now || expires > now + chrono::Duration::minutes(61) {
        return Err(AppError::Forbidden);
    }
    if let Request::Offer { manifest } = &a.request {
        if !source_credentials::accepted(
            &state.pool,
            scope.project,
            scope.credentials_project,
            field(manifest, "repository_id")?,
            field(manifest, "branch_ref")?,
            &a.source,
            field(manifest, "tree_sha")?,
            true,
        )
        .await?
        {
            return Err(AppError::Forbidden);
        }
    }
    let mut tx = state.pool.begin().await?;
    let grant = grant(&mut tx, scope.project, runner).await?;
    if grant.binding() != a.binding {
        return Err(AppError::Forbidden);
    }
    let id = a.operation_id;
    let mut job: Option<Job> = sqlx::query_as(
        "UPDATE build_runner_jobs SET contacted_at=now(),expires_at=$7
        WHERE operation_id=$1 AND runner_id=$2 AND project_id=$3 AND build_id=$4 AND binding=$5
        AND source_commit=$6 AND expires_at>now() AND NOT cancelled RETURNING *",
    )
    .bind(id)
    .bind(runner)
    .bind(scope.project)
    .bind(&a.build_id)
    .bind(&a.binding)
    .bind(&a.source)
    .bind(expires)
    .fetch_optional(&mut *tx)
    .await?;
    if let Request::Offer { manifest } = &a.request {
        if manifest["platform"] != grant.platform || manifest.to_string().len() > 65536 {
            return Err(AppError::Forbidden);
        }
        if let Some(existing) = &job {
            if parse(&existing.job)?["manifest"] != *manifest {
                return Err(AppError::Forbidden);
            }
        } else {
            if !grant.free {
                return Err(AppError::Forbidden);
            }
            let mut payload = json!({"operation_id":id,"tenant":tenant_id,"project":backend,
                "runner_id":runner,"binding":a.binding,"source":a.source,"build_id":a.build_id,
                "manifest":manifest,"expires_at":a.expires_at});
            if let Some(sources) = &a.sources {
                payload["sources"] = json!(sources);
            }
            sizes(&payload, false)?;
            let (signed, key) = sign(&payload)?;
            job = sqlx::query_as(
                "INSERT INTO build_runner_jobs(operation_id,runner_id,project_id,build_id,binding,
                source_commit,expires_at,job,signing_key) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
                ON CONFLICT DO NOTHING RETURNING *",
            )
            .bind(id)
            .bind(runner)
            .bind(scope.project)
            .bind(&a.build_id)
            .bind(&a.binding)
            .bind(&a.source)
            .bind(expires)
            .bind(signed)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
        }
    }
    let job = job.ok_or(AppError::Forbidden)?;
    let reply = match a.request {
        Request::Offer { .. } => {
            json!({"job":job.job,"signing_key":job.signing_key,"received":received(&mut tx,id,false).await?})
        }
        Request::Input {
            sha384,
            offset,
            data,
        } if !job.ready => {
            put(&mut tx, &job, false, &sha384, offset, &data).await?;
            Value::Null
        }
        Request::Poll => {
            if !job.ready {
                if !complete(
                    &sizes(&parse(&job.job)?, false)?,
                    &received(&mut tx, id, false).await?,
                ) {
                    return Err(AppError::Forbidden);
                }
                sqlx::query("UPDATE build_runner_jobs SET ready=true WHERE operation_id=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            let lost: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM build_runner_handouts WHERE operation_id=$1 AND given>$2)",
            )
            .bind(id)
            .bind(ATTEMPTS)
            .fetch_one(&mut *tx)
            .await?;
            json!({"result":job.result.filter(|_|job.finished),"lost":lost})
        }
        Request::Output { sha384, offset } if job.finished => {
            get(&mut tx, id, true, &sha384, offset).await?
        }
        Request::Cancel => {
            sqlx::query("UPDATE build_runner_jobs SET cancelled=true WHERE operation_id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Value::Null
        }
        _ => return Err(AppError::Forbidden),
    };
    tx.commit().await?;
    Ok(Json(reply))
}

#[derive(Deserialize)]
struct MachineRequest {
    executor: Uuid,
    operation_id: Option<Uuid>,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Action {
    Next,
    Take,
    Input {
        sha384: String,
        offset: i64,
    },
    Check,
    Result {
        result: Value,
    },
    Output {
        sha384: String,
        offset: i64,
        data: String,
    },
    Finish,
}

/// Whether the commit of this build may still run on a registered Mac.
async fn approved(tx: &mut Tx<'_>, job: &Job) -> AppResult<bool> {
    use crate::managed_releases::source_credentials;
    let payload = parse(&job.job)?;
    let manifest = &payload["manifest"];
    let scope = source_credentials::service_scope(
        tx,
        field(&payload, "tenant")?,
        field(&payload, "project")?,
    )
    .await?;
    Ok(scope.project == job.project_id
        && source_credentials::accepted(
            &mut **tx,
            scope.project,
            scope.credentials_project,
            field(manifest, "repository_id")?,
            field(manifest, "branch_ref")?,
            field(&payload, "source")?,
            field(manifest, "tree_sha")?,
            true,
        )
        .await?)
}

/// Give the build to this attempt only: every call of an earlier one is refused from here on,
/// and what it returned is dropped. False when the commit is no longer approved, or when the
/// Mac lost the build ATTEMPTS times: the build is then lost, and the controller ends it.
async fn hand_out(tx: &mut Tx<'_>, job: &Job, executor: Uuid) -> AppResult<bool> {
    let approved = match approved(tx, job).await {
        // An archived project or an unreadable job stays so. A database that is away for a
        // moment fails this call instead, and the Mac asks again.
        Err(AppError::Unauthorized | AppError::Forbidden) => false,
        answer => answer?,
    };
    sqlx::query("DELETE FROM build_runner_chunks WHERE operation_id=$1 AND output")
        .bind(job.operation_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE build_runner_jobs SET executor=$2,result=NULL WHERE operation_id=$1")
        .bind(job.operation_id)
        .bind(executor)
        .execute(&mut **tx)
        .await?;
    let given: i64 = sqlx::query_scalar(
        "INSERT INTO build_runner_handouts AS h(operation_id,given)
        VALUES($1,CASE WHEN $2 THEN 1 ELSE $3+1 END)
        ON CONFLICT(operation_id) DO UPDATE SET given=CASE WHEN $2 THEN h.given+1 ELSE $3+1 END
        RETURNING given",
    )
    .bind(job.operation_id)
    .bind(approved)
    .bind(ATTEMPTS)
    .fetch_one(&mut **tx)
    .await?;
    Ok(given <= ATTEMPTS)
}

async fn machine(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<MachineRequest>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let (runner, _) = crate::providers::runner_sessions::authorize(&mut tx, &headers).await?;
    let discover = matches!(request.action, Action::Next);
    if discover {
        // Keep cancelled operations until lease expiry so they cannot be
        // re-created by replaying an earlier offer.
        sqlx::query("DELETE FROM build_runner_jobs WHERE expires_at<=now()")
            .execute(&mut *tx)
            .await?;
    }
    // A Mac asks for work only when it runs none. A build it took and did not finish is
    // lost, so it is handed out again. A short loss of the controller (Releases restarts
    // take minutes) does not stop a running build; it only delays handing one out.
    let job: Option<Job> = sqlx::query_as(
        "SELECT j.* FROM build_runner_jobs j WHERE runner_id=$1
        AND expires_at>now() AND ready AND NOT cancelled
        AND NOT EXISTS(SELECT FROM build_runner_handouts h
            WHERE h.operation_id=j.operation_id AND h.given>$5)
        AND CASE WHEN $3 THEN NOT finished AND contacted_at>now()-interval '90 seconds'
            ELSE operation_id=$4 AND (executor IS NULL OR executor=$2)
                AND contacted_at>now()-interval '10 minutes' END
        ORDER BY executor=$2 DESC NULLS LAST,operation_id LIMIT 1 FOR UPDATE",
    )
    .bind(runner)
    .bind(request.executor)
    .bind(discover)
    .bind(request.operation_id)
    .bind(ATTEMPTS)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(job) = job else {
        tx.commit().await?;
        return if discover {
            Ok(Json(Value::Null))
        } else {
            Err(AppError::Forbidden)
        };
    };
    let grant = grant(&mut tx, job.project_id, runner).await?;
    if grant.binding() != job.binding {
        return Err(AppError::Forbidden);
    }
    let id = job.operation_id;
    if discover
        && job.executor != Some(request.executor)
        && !hand_out(&mut tx, &job, request.executor).await?
    {
        tx.commit().await?;
        return Ok(Json(Value::Null));
    }
    let answer = match request.action {
        Action::Next => json!({"operation_id":id,"signing_key":job.signing_key}),
        Action::Take if !job.finished => {
            sqlx::query("UPDATE build_runner_jobs SET executor=$2 WHERE operation_id=$1")
                .bind(id)
                .bind(request.executor)
                .execute(&mut *tx)
                .await?;
            job.job
        }
        _ if job.executor != Some(request.executor) => return Err(AppError::Forbidden),
        Action::Check => json!({"active":!job.finished,"expires_at":job.expires_at.timestamp()}),
        Action::Input { sha384, offset } if !job.finished => {
            get(&mut tx, id, false, &sha384, offset).await?
        }
        Action::Result { result } if !job.finished => {
            let payload = verify_result(&grant.public_key, &job.job, &result)?;
            sizes(&payload, true)?;
            if job.result.as_ref().is_some_and(|r| r != &result) {
                return Err(AppError::Forbidden);
            }
            sqlx::query("UPDATE build_runner_jobs SET result=$2 WHERE operation_id=$1")
                .bind(id)
                .bind(result)
                .execute(&mut *tx)
                .await?;
            json!({"received":received(&mut tx,id,true).await?})
        }
        Action::Output {
            sha384,
            offset,
            data,
        } if !job.finished => {
            put(&mut tx, &job, true, &sha384, offset, &data).await?;
            Value::Null
        }
        Action::Finish => {
            let result = job.result.ok_or(AppError::Forbidden)?;
            let expected = sizes(&verify_result(&grant.public_key, &job.job, &result)?, true)?;
            if !complete(&expected, &received(&mut tx, id, true).await?) {
                return Err(AppError::Forbidden);
            }
            sqlx::query("UPDATE build_runner_jobs SET finished=true WHERE operation_id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Value::Null
        }
        _ => return Err(AppError::Forbidden),
    };
    tx.commit().await?;
    Ok(Json(answer))
}

#[cfg(test)]
mod tests;
