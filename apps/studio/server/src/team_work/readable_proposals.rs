//! Which of a thread's open proposals a reader may read. What a thread waits for names them
//! and counts them, so a proposal closed to the reader is left out as if it were not there.
use super::*;
use std::collections::{HashMap, HashSet};

/// The `proposals` (thread, file) that `reader` may read, by the rule that decides which
/// entries of a thread they get (`thread_conversation::readers`): one batch for each project.
/// What cannot be checked is left out.
pub(in crate::team_work) async fn among(
    conn: &mut sqlx::PgConnection,
    authz: &crate::authz::Authorization,
    reader: Uuid,
    proposals: &[(Uuid, Uuid)],
) -> AppResult<HashSet<(Uuid, Uuid)>> {
    if proposals.is_empty() {
        return Ok(HashSet::new());
    }
    let threads: HashSet<Uuid> = proposals.iter().map(|(thread, _)| *thread).collect();
    let places: Vec<(Uuid, Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id,org_id,project_id FROM resources WHERE id=ANY($1)")
            .bind(threads.into_iter().collect::<Vec<_>>())
            .fetch_all(&mut *conn)
            .await?;
    let place: HashMap<Uuid, (Uuid, Option<Uuid>)> = places
        .into_iter()
        .map(|(thread, org, project)| (thread, (org, project)))
        .collect();
    let mut asked = HashMap::<(Uuid, Option<Uuid>), HashSet<Uuid>>::new();
    for (thread, file) in proposals {
        if let Some(place) = place.get(thread) {
            asked.entry(*place).or_default().insert(*file);
        }
    }
    let mut readable = HashSet::new();
    for ((org, project), files) in asked {
        let files: Vec<Uuid> = files.into_iter().collect();
        let allowed = crate::thread_conversation::readers::readable(
            authz, conn, reader, org, project, &files,
        )
        .await;
        readable.extend(
            proposals
                .iter()
                .filter(|(thread, file)| {
                    place.get(thread) == Some(&(org, project)) && allowed.contains(file)
                })
                .copied(),
        );
    }
    Ok(readable)
}
