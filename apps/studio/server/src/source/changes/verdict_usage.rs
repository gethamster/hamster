//! Reverse links for one readable Knowledge document. A scope binding only
//! nominates candidates. The change's own verified obligation must cite the file.
use super::*;

/// Bound the number of recorded heads inspected on a document read. A submission
/// with `detail = false` reads the stored record without checking out a branch.
const CANDIDATES: i64 = 12;

pub(crate) async fn for_document(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    document: Uuid,
) -> AppResult<Vec<Value>> {
    if project_verdict_mode(state, project).await? == "off" {
        return Ok(Vec::new());
    }
    let candidates: Vec<Uuid> = sqlx::query_scalar(
        "WITH candidates AS (
            SELECT s.id, s.thread_id, s.updated_at
            FROM source_submissions s
            JOIN team_work w ON w.thread_id=s.thread_id AND w.project_id=s.project_id
            WHERE w.org_id=$1 AND s.project_id=$2
              AND (w.scope_binding->'scope' @> $4::jsonb
                OR w.scope_binding->'decisions' @> $5::jsonb
                OR w.scope_binding->'method' @> $5::jsonb
                OR w.scope_binding->'references' @> $5::jsonb
                OR w.scope_binding->'readOnDemand' @> $5::jsonb)
            ORDER BY s.updated_at DESC,s.id LIMIT $6
         )
         SELECT id FROM candidates
         WHERE thread_id IN (
             SELECT id FROM authz_permitted_resources(
                 $1,$3,ARRAY(SELECT DISTINCT thread_id FROM candidates),'read') allowed(id))
         ORDER BY updated_at DESC,id",
    )
    .bind(org)
    .bind(project)
    .bind(actor)
    .bind(json!({"fileId":document}))
    .bind(json!([{"fileId":document}]))
    .bind(CANDIDATES)
    .fetch_all(&state.pool)
    .await?;

    let ids: Vec<_> = candidates
        .iter()
        .map(|id| format!("submission:{id}"))
        .collect();
    let readable = readable_batch(state, actor, org, project, &ids).await?;
    let mut uses = Vec::new();
    let source_id = document.to_string();
    for (submission, id) in candidates.into_iter().zip(ids) {
        if !readable.contains(&id) {
            continue;
        }
        let mut change = our_git::submission(state, org, project, submission, false).await?;
        attach_verdict(state, actor, org, project, &mut change).await?;
        if !change
            .checks
            .iter()
            .any(|check| check["source"]["id"] == source_id)
        {
            continue;
        }
        if let Some(status) =
            verdict_sources::project_status(state, actor, org, project, &change, "release").await
        {
            uses.extend(citations(&status, document, &change.title));
        }
    }
    Ok(uses)
}

fn citations(status: &Value, document: Uuid, title: &str) -> Vec<Value> {
    let document = document.to_string();
    status["obligations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["source"]["id"] == document)
        .filter_map(|row| {
            let url = row["evidence_url"].as_str()?;
            Some(json!({
                "title":title, "obligation":row["name"], "status":row["status"],
                "revision":row["source"]["revision"], "url":url
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_verified_citations_to_the_open_file_link_back_to_an_obligation() {
        let file = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let link = "/projects/p/changes/submission:s?tab=evidence&obligation=check%2F1";
        let status = json!({"obligations":[
            {"name":"Unrelated","source":{"id":Uuid::new_v4()},"evidence_url":link},
            {"name":"No permission","evidence_url":link},
            {"name":"Missing link","source":{"id":file}},
            {"name":"Test coverage","source":{"id":file,"revision":revision},"status":"needs_evidence","evidence_url":link,"value":"private"}
        ]});
        assert_eq!(
            citations(&status, file, "Export"),
            vec![json!({
                "title":"Export", "obligation":"Test coverage", "status":"needs_evidence", "revision":revision,"url":link
            })]
        );
    }
}
