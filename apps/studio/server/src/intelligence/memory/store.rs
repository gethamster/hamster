//! Per-owner publication of private fact files. Fact documents and a manifest are
//! immutable object versions; a revision becomes visible only when one PostgreSQL
//! transaction moves the owner's head, records the publication receipt and refreshes the
//! derived recall index. A crash before that commit leaves unreferenced object versions
//! and no visible change; a retry with the same operation replays the committed receipt.
use super::document::{self, Fact};
use crate::{
    error::{AppError, AppResult},
    knowledge_files::Storage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// Upper bound on one owner's active facts; overflow is refused, never truncated.
pub const MAX_FACTS: i64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub org: Uuid,
    pub owner: Uuid,
}

#[derive(Clone, Debug)]
pub struct Head {
    pub revision: Option<Uuid>,
    pub sequence: i64,
    pub suppression_sequence: i64,
}

/// One active fact at the current head, as projected for recall.
#[derive(Clone, Debug)]
pub struct Indexed {
    pub fact: Uuid,
    pub version: i64,
    pub protected: bool,
    pub digest: String,
    pub object: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    organization: Uuid,
    owner: Uuid,
    revision: Uuid,
    parent_revision: Option<Uuid>,
    sequence: i64,
    facts: Vec<ManifestFact>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFact {
    id: Uuid,
    object: Value,
}

pub enum Change {
    Put(Fact),
    Remove(Uuid),
}

fn prefix(scope: Scope) -> String {
    format!("memory/{}/{}", scope.org, scope.owner)
}

pub fn fingerprint(value: &impl Serialize) -> AppResult<String> {
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(value).map_err(anyhow::Error::from)?,
    )))
}

/// Locks the owner's head for the rest of the transaction. All mutation paths
/// (explicit commands, dreaming apply, migration) serialize here.
pub async fn lock(tx: &mut Transaction<'_, Postgres>, scope: Scope) -> AppResult<Head> {
    sqlx::query("INSERT INTO memory_heads(org_id,owner_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(scope.org)
        .bind(scope.owner)
        .execute(&mut **tx)
        .await?;
    let row = sqlx::query("SELECT revision,sequence,suppression_sequence FROM memory_heads WHERE org_id=$1 AND owner_id=$2 FOR UPDATE")
        .bind(scope.org).bind(scope.owner).fetch_one(&mut **tx).await?;
    Ok(Head {
        revision: row.get("revision"),
        sequence: row.get("sequence"),
        suppression_sequence: row.get("suppression_sequence"),
    })
}

pub async fn indexed(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    fact: Uuid,
) -> AppResult<Option<Indexed>> {
    let row = sqlx::query("SELECT fact_id,version,origin,protected,digest,object_ref FROM memory_fact_index WHERE org_id=$1 AND owner_id=$2 AND fact_id=$3")
        .bind(scope.org).bind(scope.owner).bind(fact).fetch_optional(&mut **tx).await?;
    Ok(row.map(|row| project(&row)))
}

pub async fn all(tx: &mut Transaction<'_, Postgres>, scope: Scope) -> AppResult<Vec<Indexed>> {
    let rows = sqlx::query("SELECT fact_id,version,origin,protected,digest,object_ref FROM memory_fact_index WHERE org_id=$1 AND owner_id=$2 ORDER BY fact_id")
        .bind(scope.org).bind(scope.owner).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(project).collect())
}

fn project(row: &sqlx::postgres::PgRow) -> Indexed {
    Indexed {
        fact: row.get("fact_id"),
        version: row.get("version"),
        protected: row.get("protected"),
        digest: row.get("digest"),
        object: row.get("object_ref"),
    }
}

pub async fn read(storage: &Storage, object: &Value) -> AppResult<Fact> {
    let reference = serde_json::from_value(object.clone()).map_err(anyhow::Error::from)?;
    let bytes = storage.read(&reference).await?;
    Fact::parse(&String::from_utf8(bytes).map_err(anyhow::Error::from)?)
}

/// Reads several facts concurrently, preserving order.
pub async fn read_many(storage: &Storage, objects: &[Value]) -> AppResult<Vec<Fact>> {
    futures::future::try_join_all(objects.iter().map(|object| read(storage, object))).await
}

/// Publishes `changes` on top of the locked `head`. Callers validate the whole batch
/// first; this only uploads, writes the manifest and commits the control-plane rows.
pub async fn publish(
    tx: &mut Transaction<'_, Postgres>,
    storage: &Storage,
    scope: Scope,
    actor: Uuid,
    head: &Head,
    operation: &str,
    fingerprint: &str,
    changes: Vec<Change>,
) -> AppResult<Uuid> {
    let mut current = all(tx, scope).await?;
    let mut uploaded = Vec::new();
    for change in changes {
        match change {
            Change::Remove(fact) => {
                let before = current.len();
                current.retain(|f| f.fact != fact);
                if current.len() == before {
                    return Err(AppError::NotFound);
                }
            }
            Change::Put(fact) => {
                if fact.meta.organization != scope.org || fact.meta.owner != scope.owner {
                    return Err(AppError::Forbidden);
                }
                fact.validate()?;
                let key = format!("{}/facts/{}", prefix(scope), fact.meta.fact);
                let object = storage.put(&key, fact.render()?.into_bytes()).await?;
                let object = serde_json::to_value(object).map_err(anyhow::Error::from)?;
                current.retain(|f| f.fact != fact.meta.fact);
                current.push(Indexed {
                    fact: fact.meta.fact,
                    version: fact.meta.version,
                    protected: fact.meta.protected,
                    digest: fact.digest(),
                    object: object.clone(),
                });
                uploaded.push((fact, object));
            }
        }
    }
    if current.len() as i64 > MAX_FACTS {
        return Err(AppError::Conflict(format!(
            "Private memory holds at most {MAX_FACTS} active facts; forget or consolidate some first."
        )));
    }
    current.sort_by_key(|f| f.fact);
    let revision = Uuid::new_v4();
    let sequence = head.sequence + 1;
    let manifest = Manifest {
        schema_version: 1,
        organization: scope.org,
        owner: scope.owner,
        revision,
        parent_revision: head.revision,
        sequence,
        facts: current
            .iter()
            .map(|f| ManifestFact {
                id: f.fact,
                object: f.object.clone(),
            })
            .collect(),
    };
    let reference = storage
        .put(
            &format!("{}/manifests/{revision}.json", prefix(scope)),
            serde_json::to_vec(&manifest).map_err(anyhow::Error::from)?,
        )
        .await?;
    let reference = serde_json::to_value(reference).map_err(anyhow::Error::from)?;
    sqlx::query("INSERT INTO memory_publications(org_id,owner_id,revision,parent_revision,sequence,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(scope.org).bind(scope.owner).bind(revision).bind(head.revision).bind(sequence)
        .bind(actor).bind(operation).bind(fingerprint).bind(&reference).execute(&mut **tx).await?;
    sqlx::query("UPDATE memory_heads SET revision=$3,sequence=$4 WHERE org_id=$1 AND owner_id=$2")
        .bind(scope.org)
        .bind(scope.owner)
        .bind(revision)
        .bind(sequence)
        .execute(&mut **tx)
        .await?;
    // The index mirrors the manifest exactly; removed facts lose their projection.
    let keep: Vec<Uuid> = current.iter().map(|f| f.fact).collect();
    sqlx::query(
        "DELETE FROM memory_fact_index WHERE org_id=$1 AND owner_id=$2 AND NOT (fact_id = ANY($3))",
    )
    .bind(scope.org)
    .bind(scope.owner)
    .bind(&keep)
    .execute(&mut **tx)
    .await?;
    for (fact, object) in uploaded {
        index(tx, scope, &fact, &object).await?;
    }
    Ok(revision)
}

async fn index(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    fact: &Fact,
    object: &Value,
) -> AppResult<()> {
    sqlx::query("INSERT INTO memory_fact_index(org_id,owner_id,fact_id,version,origin,protected,digest,object_ref,title,search,valid_until,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,setweight(to_tsvector('english',$9),'A')||to_tsvector('english',$10),$11,$12) ON CONFLICT(org_id,owner_id,fact_id) DO UPDATE SET version=excluded.version,origin=excluded.origin,protected=excluded.protected,digest=excluded.digest,object_ref=excluded.object_ref,title=excluded.title,search=excluded.search,valid_until=excluded.valid_until,updated_at=excluded.updated_at")
        .bind(scope.org).bind(scope.owner).bind(fact.meta.fact).bind(fact.meta.version)
        .bind(fact.meta.origin.as_str()).bind(fact.meta.protected).bind(fact.digest()).bind(object)
        .bind(&fact.title).bind(&fact.body).bind(fact.meta.valid_until).bind(fact.meta.updated)
        .execute(&mut **tx).await?;
    Ok(())
}

/// Rebuilds the derived index from the authoritative head manifest, as after a
/// database restore or a lost projection (`studio memory reindex`). Forgotten facts are absent from the manifest, so
/// they cannot reappear.
pub async fn reindex_tx(
    tx: &mut Transaction<'_, Postgres>,
    storage: &Storage,
    scope: Scope,
) -> AppResult<usize> {
    let head = lock(tx, scope).await?;
    sqlx::query("DELETE FROM memory_fact_index WHERE org_id=$1 AND owner_id=$2")
        .bind(scope.org)
        .bind(scope.owner)
        .execute(&mut **tx)
        .await?;
    let Some(revision) = head.revision else {
        return Ok(0);
    };
    let reference: Value = sqlx::query_scalar(
        "SELECT manifest_ref FROM memory_publications WHERE org_id=$1 AND owner_id=$2 AND revision=$3",
    )
    .bind(scope.org)
    .bind(scope.owner)
    .bind(revision)
    .fetch_one(&mut **tx)
    .await?;
    let reference = serde_json::from_value(reference).map_err(anyhow::Error::from)?;
    let manifest: Manifest =
        serde_json::from_slice(&storage.read(&reference).await?).map_err(anyhow::Error::from)?;
    if manifest.organization != scope.org
        || manifest.owner != scope.owner
        || manifest.revision != revision
    {
        return Err(AppError::Unavailable(
            "Private memory manifest identity mismatch.".into(),
        ));
    }
    let objects: Vec<Value> = manifest.facts.iter().map(|f| f.object.clone()).collect();
    let facts = read_many(storage, &objects).await?;
    for (fact, entry) in facts.iter().zip(&manifest.facts) {
        if fact.meta.fact != entry.id
            || fact.meta.owner != scope.owner
            || fact.meta.organization != scope.org
        {
            return Err(AppError::Unavailable(
                "Private memory fact identity mismatch.".into(),
            ));
        }
        index(tx, scope, fact, &entry.object).await?;
    }
    Ok(facts.len())
}

/// A forgotten fact's deletion control. Retains hashes and evidence identities only.
pub struct Suppression {
    pub fact: Option<Uuid>,
    pub digest: Option<String>,
    pub words: Vec<String>,
    pub evidence: Vec<String>,
    pub legacy_key: Option<String>,
}

pub async fn suppress(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    actor: Uuid,
    operation: &str,
    suppression: Suppression,
) -> AppResult<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_suppressions(id,org_id,owner_id,fact_id,digest,word_hashes,evidence_refs,legacy_key_digest,forgotten_by,forget_operation) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(id).bind(scope.org).bind(scope.owner).bind(suppression.fact).bind(suppression.digest)
        .bind(&suppression.words).bind(&suppression.evidence)
        .bind(suppression.legacy_key.map(|k| document::digest(&k)))
        .bind(actor).bind(operation).execute(&mut **tx).await?;
    bump_suppressions(tx, scope).await?;
    Ok(id)
}

pub async fn bump_suppressions(tx: &mut Transaction<'_, Postgres>, scope: Scope) -> AppResult<()> {
    sqlx::query("UPDATE memory_heads SET suppression_sequence=suppression_sequence+1 WHERE org_id=$1 AND owner_id=$2")
        .bind(scope.org).bind(scope.owner).execute(&mut **tx).await?;
    Ok(())
}

/// Which active deletion control, if any, a candidate wording or its evidence matches.
pub struct Match {
    pub id: Uuid,
}

pub async fn suppressed(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    title: Option<&str>,
    body: &str,
    evidence: &[String],
) -> AppResult<Option<Match>> {
    let digest = document::digest(body);
    let title_digest = title.map(document::digest);
    let candidate: std::collections::BTreeSet<String> = document::word_hashes(scope.owner, body)
        .into_iter()
        .collect();
    let rows = sqlx::query("SELECT id,digest,word_hashes,evidence_refs,legacy_key_digest FROM memory_suppressions WHERE org_id=$1 AND owner_id=$2 AND restored_at IS NULL ORDER BY forgotten_at,id")
        .bind(scope.org).bind(scope.owner).fetch_all(&mut **tx).await?;
    for row in rows {
        let id: Uuid = row.get("id");
        if row.get::<Option<String>, _>("digest").as_deref() == Some(digest.as_str()) {
            return Ok(Some(Match { id }));
        }
        if let (Some(key), Some(title)) = (
            row.get::<Option<String>, _>("legacy_key_digest"),
            title_digest.as_deref(),
        ) && key == title
        {
            return Ok(Some(Match { id }));
        }
        let words: std::collections::BTreeSet<String> = row
            .get::<Vec<String>, _>("word_hashes")
            .into_iter()
            .collect();
        if document::containment(&words, &candidate) >= document::SIMILAR {
            return Ok(Some(Match { id }));
        }
        let refs: Vec<String> = row.get("evidence_refs");
        if evidence.iter().any(|e| refs.contains(e)) {
            return Ok(Some(Match { id }));
        }
    }
    Ok(None)
}

pub async fn restore(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    suppression: Uuid,
    actor: Uuid,
    operation: &str,
) -> AppResult<()> {
    sqlx::query("UPDATE memory_suppressions SET restored_at=now(),restored_by=$4,restore_operation=$5 WHERE id=$1 AND org_id=$2 AND owner_id=$3 AND restored_at IS NULL")
        .bind(suppression).bind(scope.org).bind(scope.owner).bind(actor).bind(operation)
        .execute(&mut **tx).await?;
    bump_suppressions(tx, scope).await
}

/// Operator command: rebuild every owner's recall projection from its head manifest.
pub async fn reindex_all(state: &crate::AppState, storage: &Storage) -> AppResult<(usize, usize)> {
    let owners: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT org_id,owner_id FROM memory_heads ORDER BY 1,2")
            .fetch_all(&state.pool)
            .await?;
    let mut facts = 0;
    for (org, owner) in &owners {
        let mut tx = state.pool.begin().await?;
        facts += reindex_tx(
            &mut tx,
            storage,
            Scope {
                org: *org,
                owner: *owner,
            },
        )
        .await?;
        tx.commit().await?;
    }
    Ok((owners.len(), facts))
}
