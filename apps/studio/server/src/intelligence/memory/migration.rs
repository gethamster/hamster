//! Forward migration of legacy `intelligence_memory` records into the owner's fact
//! files. Each owner migrates once, under the same head lock as every other memory
//! mutation, before any read or write of their memory. Live records keep their
//! resource ID as the fact ID, their owner, source provenance and explicit protection;
//! tombstoned records become deletion controls keyed by their former key. Legacy rows
//! are left unread afterwards and removed by a later contract migration.
use super::{
    document::{self, Attestation, Fact, Meta, Origin},
    store::{self, Change, Scope},
};
use crate::{AppState, error::AppResult, knowledge_files::Storage};
use sqlx::Row;
use uuid::Uuid;

const OPERATION: &str = "legacy-migration";

pub async fn ensure(state: &AppState, storage: &Storage, scope: Scope) -> AppResult<()> {
    let done: Option<bool> = sqlx::query_scalar(
        "SELECT legacy_migrated_at IS NOT NULL FROM memory_heads WHERE org_id=$1 AND owner_id=$2",
    )
    .bind(scope.org)
    .bind(scope.owner)
    .fetch_optional(&state.pool)
    .await?;
    if done == Some(true) {
        return Ok(());
    }
    migrate(state, storage, scope).await.map(|_| ())
}

/// Migrates one owner; returns (live facts, forgotten records) moved, or zeros if done.
pub async fn migrate(
    state: &AppState,
    storage: &Storage,
    scope: Scope,
) -> AppResult<(usize, usize)> {
    let mut tx = state.pool.begin().await?;
    let head = store::lock(&mut tx, scope).await?;
    let done: bool = sqlx::query_scalar(
        "SELECT legacy_migrated_at IS NOT NULL FROM memory_heads WHERE org_id=$1 AND owner_id=$2",
    )
    .bind(scope.org)
    .bind(scope.owner)
    .fetch_one(&mut *tx)
    .await?;
    if done {
        tx.commit().await?;
        return Ok((0, 0));
    }
    let rows = sqlx::query("SELECT m.resource_id,m.key,m.origin,k.body,k.source_resource_id,k.source_version,k.tombstoned_at IS NOT NULL AS deleted,r.created_at,r.updated_at FROM intelligence_memory m JOIN intelligence_records k ON k.resource_id=m.resource_id JOIN resources r ON r.id=m.resource_id WHERE m.org_id=$1 AND m.owner_id=$2 ORDER BY r.created_at,m.resource_id FOR UPDATE OF m")
        .bind(scope.org).bind(scope.owner).fetch_all(&mut *tx).await?;
    let mut facts = Vec::new();
    let mut forgotten = 0;
    for row in rows {
        let id: Uuid = row.get("resource_id");
        let key: String = row.get("key");
        if row.get::<bool, _>("deleted") {
            store::suppress(
                &mut tx,
                scope,
                scope.owner,
                OPERATION,
                store::Suppression {
                    fact: Some(id),
                    digest: None,
                    words: Vec::new(),
                    evidence: vec![format!("legacy:{id}")],
                    legacy_key: Some(key),
                },
            )
            .await?;
            forgotten += 1;
            continue;
        }
        let mut evidence = vec![format!("legacy:{id}")];
        if let (Some(source), Some(version)) = (
            row.get::<Option<Uuid>, _>("source_resource_id"),
            row.get::<Option<i64>, _>("source_version"),
        ) {
            evidence.push(format!("resource:{source}@{version}"));
        }
        let explicit = row.get::<String, _>("origin") == "explicit";
        facts.push(Change::Put(Fact {
            meta: Meta {
                schema: document::SCHEMA,
                fact: id,
                version: 1,
                organization: scope.org,
                owner: scope.owner,
                origin: Origin::Migrated,
                protected: explicit,
                attestation: Attestation::Migration,
                evidence,
                supersedes: vec![],
                created: row.get("created_at"),
                updated: row.get("updated_at"),
                valid_until: None,
            },
            title: key,
            body: row.get("body"),
        }));
    }
    let live = facts.len();
    if live > 0 {
        let fingerprint = store::fingerprint(&(scope.org, scope.owner, live, forgotten))?;
        store::publish(
            &mut tx,
            storage,
            scope,
            scope.owner,
            &head,
            OPERATION,
            &fingerprint,
            facts,
        )
        .await?;
    }
    sqlx::query("UPDATE memory_heads SET legacy_migrated_at=now() WHERE org_id=$1 AND owner_id=$2")
        .bind(scope.org)
        .bind(scope.owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if live + forgotten > 0 {
        tracing::info!(org = %scope.org, owner = %scope.owner, live, forgotten, "Private memory migrated to files");
    }
    Ok((live, forgotten))
}

/// Operator command: migrate every owner who still has legacy records.
pub async fn migrate_all(state: &AppState, storage: &Storage) -> AppResult<(usize, usize, usize)> {
    let owners: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT DISTINCT m.org_id,m.owner_id FROM intelligence_memory m LEFT JOIN memory_heads h ON h.org_id=m.org_id AND h.owner_id=m.owner_id WHERE h.legacy_migrated_at IS NULL ORDER BY 1,2")
        .fetch_all(&state.pool).await?;
    let (mut live, mut forgotten) = (0, 0);
    for (org, owner) in &owners {
        let (l, f) = migrate(
            state,
            storage,
            Scope {
                org: *org,
                owner: *owner,
            },
        )
        .await?;
        live += l;
        forgotten += f;
    }
    Ok((owners.len(), live, forgotten))
}
