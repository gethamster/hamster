//! Which entries a reader gets. An entry about a document carries its title, what people said
//! about it and how it changed, so it is as private as the document: a reader who may not read
//! the document gets neither the entry nor a sign that one was left out. The check is the one a
//! knowledge read makes: a document with access rights of its own is read under them, any other
//! file under its project's. It is asked once for a whole page, and when it cannot be answered
//! the entries stay out.
use super::*;
use crate::{AppState, agent_access::Grant};
use std::collections::HashSet;

/// The documents `entry` names: the one it is about, and both sides of a revision. `None` when
/// one cannot be told, which no reader gets.
fn named(entry: &Value) -> Option<Vec<Uuid>> {
    let about = &entry["about"];
    let mut ids = Vec::new();
    if about["kind"] == "document" {
        ids.push(about["id"].as_str()?.parse().ok()?);
    }
    for key in ["documentId", "previousDocumentId"] {
        let id = &entry["data"][key];
        if !id.is_null() {
            ids.push(id.as_str()?.parse().ok()?);
        }
    }
    Some(ids)
}

/// Every document `entries` name, once each.
pub(crate) fn documents(entries: &[Value]) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = entries.iter().filter_map(named).flatten().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The entries whose documents are all in `allowed`; an entry that names none always stays.
pub(crate) fn keep(entries: Vec<Value>, allowed: &HashSet<Uuid>) -> Vec<Value> {
    entries
        .into_iter()
        .filter(|entry| named(entry).is_some_and(|ids| ids.iter().all(|id| allowed.contains(id))))
        .collect()
}

/// The documents among `ids` a reader may read, given `visible`: the answer of one permission
/// batch that asked for `ids` and `project`. Only a file missing from it is looked up, to tell
/// one that is closed to the reader from one with no access rights of its own.
pub(crate) async fn settled(
    conn: &mut PgConnection,
    ids: &[Uuid],
    project: Option<Uuid>,
    visible: &HashSet<Uuid>,
) -> HashSet<Uuid> {
    let mut allowed: HashSet<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| visible.contains(id))
        .collect();
    let missing: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| !visible.contains(id))
        .collect();
    if missing.is_empty() || !project.is_some_and(|project| visible.contains(&project)) {
        return allowed;
    }
    match sqlx::query_scalar::<_, Uuid>("SELECT id FROM resources WHERE id=ANY($1)")
        .bind(&missing)
        .fetch_all(&mut *conn)
        .await
    {
        Ok(governed) => allowed.extend(missing.into_iter().filter(|id| !governed.contains(id))),
        Err(error) => tracing::warn!(%error, "thread entries left out: access not read"),
    }
    allowed
}

/// The documents among `ids` that `actor` may read, asked in one batch.
pub(crate) async fn readable(
    authz: &crate::authz::Authorization,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    project: Option<Uuid>,
    ids: &[Uuid],
) -> HashSet<Uuid> {
    if ids.is_empty() {
        return HashSet::new();
    }
    let asked: Vec<Uuid> = ids.iter().copied().chain(project).collect();
    let mut visible = HashSet::new();
    for chunk in asked.chunks(500) {
        match authz
            .filter_visible_in_tx(conn, actor, org, chunk.to_vec(), "read")
            .await
        {
            Ok(found) => visible.extend(found),
            Err(error) => {
                tracing::warn!(%error, "thread entries left out: access not checked");
                return HashSet::new();
            }
        }
    }
    settled(conn, ids, project, &visible).await
}

/// `entries` as the member behind `grant` gets them, within the connection's project.
pub(crate) async fn for_grant(
    state: &AppState,
    conn: &mut PgConnection,
    grant: &Grant,
    entries: Vec<Value>,
) -> Vec<Value> {
    let authz = state
        .authz
        .within_project(grant.org_id, grant.project_id, grant.id);
    let allowed = readable(
        &authz,
        conn,
        grant.actor_id,
        grant.org_id,
        Some(grant.project_id),
        &documents(&entries),
    )
    .await;
    keep(entries, &allowed)
}

/// Whether the member behind `grant` gets this one entry. A pickup quotes the entry it is
/// about, so it follows that one.
pub(crate) async fn shows(
    state: &AppState,
    conn: &mut PgConnection,
    grant: &Grant,
    entry: &Value,
) -> AppResult<bool> {
    let mut asked = vec![entry.clone()];
    if entry["kind"] == "picked_up" {
        let on = entry["about"]["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok());
        let Some(on) = on else { return Ok(false) };
        let Some((on, _, _)) = super::entry(conn, grant.org_id, on).await? else {
            return Ok(false);
        };
        asked.push(on);
    }
    let count = asked.len();
    Ok(for_grant(state, conn, grant, asked).await.len() == count)
}

/// One page of a thread's conversation as the member behind `grant` gets it, and where the
/// older page starts. The page is counted before entries are left out, so paging goes on past
/// them.
pub(crate) async fn page(
    state: &AppState,
    conn: &mut PgConnection,
    grant: &Grant,
    thread: Uuid,
    before: Option<DateTime<Utc>>,
    limit: i64,
) -> AppResult<(Vec<Value>, Option<Value>)> {
    let entries = thread_entries(conn, thread, before, limit).await?;
    let earlier = (entries.len() as i64 == limit)
        .then(|| entries.first().map(|entry| entry["at"].clone()))
        .flatten();
    Ok((for_grant(state, conn, grant, entries).await, earlier))
}

/// Whether access to any of `ids` is narrower than to the thread it is on: not inherited, or
/// refused to someone. A shared channel is asked about its readers only then.
pub(crate) async fn narrowed(pool: &sqlx::PgPool, ids: &[Uuid]) -> AppResult<bool> {
    if ids.is_empty() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources r WHERE r.id=ANY($1) AND (r.private \
           OR EXISTS(SELECT 1 FROM authz_grants g WHERE g.org_id=r.org_id AND g.resource_id=r.id AND g.effect='deny')))",
    )
    .bind(ids)
    .fetch_one(pool)
    .await?)
}

/// Documents with narrower access than their thread, for the database tests of each surface.
#[cfg(test)]
pub(crate) mod fixture {
    use super::*;

    /// A document under `parent`, readable as `parent` is.
    pub(crate) async fn document(
        state: &AppState,
        owner: &Grant,
        parent: Uuid,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
            .bind(id).bind(owner.org_id).bind(owner.project_id).bind(parent).bind(owner.actor_id)
            .bind(json!({"format": "okf", "fileId": id, "projectId": owner.project_id}))
            .execute(&state.pool).await?;
        Ok(id)
    }

    /// Refuses `resource` to the member behind `grant`.
    pub(crate) async fn deny(
        state: &AppState,
        grant: &Grant,
        resource: Uuid,
    ) -> anyhow::Result<()> {
        let done = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(grant.org_id).bind(resource).bind(grant.actor_id)
            .execute(&state.pool).await?;
        anyhow::ensure!(done.rows_affected() == 1, "no role to deny");
        Ok(())
    }

    /// Switches inherited access to `resource` off, for everyone but the member behind `grant`.
    pub(crate) async fn keep_to(
        state: &AppState,
        grant: &Grant,
        resource: Uuid,
    ) -> anyhow::Result<()> {
        let mut tx = state.pool.begin().await?;
        sqlx::query("UPDATE resources SET private=true WHERE id=$1")
            .bind(resource)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, grant.org_id, resource, grant.actor_id)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_stays_only_when_every_document_it_names_is_readable() {
        let (open, closed) = (Uuid::new_v4(), Uuid::new_v4());
        let about = |id: Uuid| json!({"kind": "document", "id": id.to_string()});
        let entries = vec![
            json!({"entryId": "plain", "about": null, "data": {}}),
            json!({"entryId": "change", "about": {"kind": "change", "id": "submission:1"}, "data": {}}),
            json!({"entryId": "open", "about": about(open), "data": {}}),
            json!({"entryId": "closed", "about": about(closed), "data": {"title": "Pay bands"}}),
            json!({"entryId": "replaces", "about": about(open), "data": {"documentId": open, "previousDocumentId": closed}}),
            json!({"entryId": "handed over", "about": null, "data": {"documentId": closed}}),
            json!({"entryId": "unknown", "about": {"kind": "document", "id": null}, "data": {}}),
        ];
        let mut both = vec![open, closed];
        both.sort_unstable();
        assert_eq!(documents(&entries), both);
        let kept = keep(entries, &HashSet::from([open]));
        let ids: Vec<&str> = kept
            .iter()
            .map(|entry| entry["entryId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["plain", "change", "open"]);
    }
}
