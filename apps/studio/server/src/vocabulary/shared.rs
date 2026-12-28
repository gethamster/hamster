//! Which threads and documents vocabulary may learn from. A term is a project document without
//! access rights of its own: everyone who reads the project reads its names and definition. So
//! nothing is learned from a thread or document that one of them may not read, nor from what
//! was written on it.
use crate::error::AppResult;
use sqlx::PgPool;
use uuid::Uuid;

/// The threads and documents of `project` that not every reader of the project may read: private,
/// refused to somebody, or under one that is. A place of the organization that names no project
/// can hold work of this one too, so those count as well.
pub(super) async fn closed(pool: &PgPool, project: Uuid) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "WITH RECURSIVE closed AS ( \
             SELECT r.org_id,r.id,r.kind FROM projects p JOIN resources r ON r.org_id=p.org_id AND (r.project_id=p.id OR r.project_id IS NULL) \
             WHERE p.id=$1 AND r.kind NOT IN ('organization','business_unit','project') AND (r.private OR EXISTS(SELECT 1 FROM authz_grants g \
                 WHERE g.org_id=r.org_id AND g.resource_id=r.id AND g.effect='deny')) \
             UNION \
             SELECT r.org_id,r.id,r.kind FROM closed c JOIN resources r ON r.org_id=c.org_id AND r.parent_id=c.id \
         ) SELECT id FROM closed WHERE kind IN ('thread','document')",
    )
    .bind(project)
    .fetch_all(pool)
    .await?)
}

/// Withdraws what was already read from `closed`, and from comments, changes, messages and
/// delivery reports on it: the text is deleted, and a term that rests on nothing else is retired
/// by review. Whoever reads recorded text calls this first, since access can have been narrowed
/// after the text was read.
pub(super) async fn withdraw(pool: &PgPool, project: Uuid, closed: &[Uuid]) -> AppResult<u64> {
    if closed.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(
        "UPDATE vocabulary_evidence SET state='revoked',excerpt=NULL \
         WHERE project_id=$1 AND NOT private AND state<>'revoked' AND ( \
             split_part(reference,'@',1) IN ( \
                 SELECT 'document:'||id FROM unnest($2::uuid[]) id \
                 UNION ALL SELECT 'thread:'||id FROM unnest($2::uuid[]) id \
                 UNION ALL SELECT 'comment:'||a.id FROM thread_activity a WHERE a.project_id=$1 AND a.kind='comment' \
                     AND (a.thread_id=ANY($2) OR (a.subject_kind='document' AND a.subject_id IN (SELECT id::text FROM unnest($2::uuid[]) id))) \
                 UNION ALL SELECT 'change:'||s.id FROM source_submissions s WHERE s.project_id=$1 AND s.thread_id=ANY($2)) \
             OR split_part(reference,'/',1) IN ( \
                 SELECT 'message:'||c.id FROM agent_conversations c WHERE c.project_id=$1 AND c.thread_id=ANY($2) \
                 UNION ALL SELECT 'delivery:'||id FROM unnest($2::uuid[]) id))",
    )
    .bind(project)
    .bind(closed)
    .execute(pool)
    .await?
    .rows_affected())
}
