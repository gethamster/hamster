//! The threads that contributed a knowledge document (decision "A knowledge document names the
//! threads that contributed it"): where it was proposed, where a new version of it was proposed,
//! and where it was brought in after it was published. Each read of a document carries them as
//! `threads`, so a reader gets from a decision to the work behind it in one step.
//!
//! The links are read from records that already exist (thread artifacts, proposals brought to a
//! thread, decision records and the attach event), so every older document shows its threads
//! without a backfill. A thread the reader may not read is left out.
use super::*;

/// A thread the document came from.
pub(crate) const PROPOSED: &str = "proposed";
/// A thread where a new version of the document was proposed.
pub(crate) const REVISED: &str = "revised";
/// A thread that put the document on itself after it was already published.
pub(crate) const BROUGHT: &str = "brought";

/// How long after its first publication putting a document on a thread reads as bringing it in.
/// Publishing with the thread puts it there within seconds, so that reads as proposed there.
const BROUGHT_AFTER_MINUTES: i32 = 10;

/// The thread links of `document`, and of the documents that revise it (`revisers`), from one
/// query: (thread, title, role, when). A thread can come back more than once.
const LINKS: &str = r#"
WITH links(thread_id, role, at) AS (
    SELECT a.thread_id,
           CASE WHEN EXISTS (
               SELECT 1 FROM audit_events e
               WHERE e.resource_id = a.document_id AND e.action = $3
                 AND e.data->>'threadId' = a.thread_id::text
                 AND e.data->>'publishedAt' IS NOT NULL
                 AND (e.data->>'publishedAt')::timestamptz < e.created_at - make_interval(mins => $4)
           ) THEN 'brought' ELSE 'proposed' END,
           a.created_at
    FROM workspace_artifacts a WHERE a.document_id = $1
  UNION ALL
    SELECT p.thread_id, 'proposed', NULL::timestamptz
    FROM knowledge_file_proposals p WHERE p.file_id = $1
  UNION ALL
    SELECT c.thread_id, 'proposed', c.accepted_at
    FROM knowledge_file_acceptances c
    WHERE c.file_id = $1 AND c.thread_id IS NOT NULL
  UNION ALL
    SELECT a.thread_id, 'revised', a.created_at
    FROM workspace_artifacts a WHERE a.document_id = ANY($2)
  UNION ALL
    SELECT p.thread_id, 'revised', NULL::timestamptz
    FROM knowledge_file_proposals p WHERE p.file_id = ANY($2)
)
SELECT l.thread_id, t.title, l.role, l.at
FROM links l
JOIN workspace_threads t ON t.id = l.thread_id
JOIN resources r ON r.id = l.thread_id AND r.org_id = $5 AND r.kind = 'thread'
"#;

/// One thread link as read, before it is ordered and kept once per thread.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Link {
    pub thread: Uuid,
    pub title: String,
    pub role: &'static str,
    pub at: Option<chrono::DateTime<chrono::Utc>>,
}

fn rank(role: &str) -> u8 {
    match role {
        PROPOSED => 0,
        REVISED => 1,
        _ => 2,
    }
}

fn role(word: &str) -> &'static str {
    match word {
        PROPOSED => PROPOSED,
        REVISED => REVISED,
        _ => BROUGHT,
    }
}

/// Each thread once, with its first role (proposed, then revised, then brought), in role order
/// and then oldest first. A link with no time sorts after the dated ones of its role.
pub(crate) fn ordered(mut links: Vec<Link>) -> Vec<Link> {
    links.sort_by(|a, b| {
        rank(a.role)
            .cmp(&rank(b.role))
            .then_with(|| match (a.at, b.at) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.thread.cmp(&b.thread))
    });
    let mut seen = std::collections::HashSet::new();
    links.retain(|link| seen.insert(link.thread));
    links
}

/// The documents that revise `found`'s document (`supabuild.revises` backlinks), at any standing:
/// a pending version still waiting, or one already folded in.
fn revisers(found: &Value) -> Vec<Uuid> {
    found["links"]["backlinks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|link| link["rel"] == okf::REVISES)
        .filter_map(|link| link["document"]["id"].as_str()?.parse().ok())
        .collect()
}

/// The threads that contributed `document` (and the documents that revise it, `revisers`) and
/// that `actor` may read, in role order. The one place a document's threads are read: the
/// document read's `threads`, and the single thread a decision event or the document page names.
pub(crate) async fn contributing(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    document: Uuid,
    revisers: &[Uuid],
) -> AppResult<Vec<Link>> {
    let rows = sqlx::query(LINKS)
        .bind(document)
        .bind(revisers)
        .bind(thread::ATTACHED)
        .bind(BROUGHT_AFTER_MINUTES)
        .bind(org)
        .fetch_all(&state.pool)
        .await?;
    let links = rows
        .iter()
        .map(|row| Link {
            thread: row.get("thread_id"),
            title: row.get("title"),
            role: role(row.get::<&str, _>("role")),
            at: row.get("at"),
        })
        .collect();
    let mut readable = Vec::new();
    for link in ordered(links) {
        if state
            .authz
            .check(actor, org, link.thread, "read")
            .await
            .is_ok()
        {
            readable.push(link);
        }
    }
    Ok(readable)
}

/// `found` (a `knowledge.get` result) with `threads`: each thread that contributed the document
/// and that the reader may read, as `{threadId, title, studioUrl, role}`. A document that is gone
/// carries none.
pub(super) async fn with_threads(
    state: &AppState,
    authority: &Authority<'_>,
    mut found: Value,
) -> AppResult<Value> {
    let Some(document) = found["document"]["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(found);
    };
    let links = contributing(
        state,
        authority.actor_id,
        authority.org_id,
        document,
        &revisers(&found),
    )
    .await?;
    let origin = state.config.public_origin.trim_end_matches('/');
    let threads: Vec<Value> = links
        .iter()
        .map(|link| {
            json!({
                "threadId": link.thread,
                "title": link.title,
                "studioUrl": crate::system_mcp::links::thread(origin, &link.thread.to_string()),
                "role": link.role,
            })
        })
        .collect();
    found["threads"] = json!(threads);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(n: u128, role: &'static str, minute: Option<i64>) -> Link {
        Link {
            thread: Uuid::from_u128(n),
            title: format!("Thread {n}"),
            role,
            at: minute.map(|m| chrono::DateTime::from_timestamp(m * 60, 0).unwrap()),
        }
    }

    #[test]
    fn a_thread_is_listed_once_with_its_first_role_in_role_order() {
        let links = vec![
            link(3, BROUGHT, Some(1)),
            link(2, REVISED, Some(5)),
            link(1, PROPOSED, None),
            link(1, PROPOSED, Some(9)),
            link(2, PROPOSED, Some(7)),
            link(4, REVISED, Some(2)),
        ];
        let listed: Vec<(u128, &str)> = ordered(links)
            .into_iter()
            .map(|l| (l.thread.as_u128(), l.role))
            .collect();
        assert_eq!(
            listed,
            vec![(2, PROPOSED), (1, PROPOSED), (4, REVISED), (3, BROUGHT)]
        );
    }

    #[test]
    fn revisers_are_the_documents_that_revise_this_one() {
        let reviser = Uuid::from_u128(7);
        let found = json!({"links": {"backlinks": [
            {"rel": okf::REVISES, "document": {"id": reviser, "standing": "superseded"}},
            {"rel": "references", "document": {"id": Uuid::from_u128(8)}},
        ]}});
        assert_eq!(revisers(&found), vec![reviser]);
    }
}

#[cfg(test)]
#[path = "origin_threads_tests.rs"]
mod database_tests;
