//! The image each thread sandbox started from, as sandbox access decided it.
//!
//! Access decides at placement whether a project's `snap-` template serves
//! the project's recorded snapshot and reports that decision to the lifecycle
//! owner, which forwards it with the activation that makes the sandbox the
//! thread's. Studio keeps one `thread.start_image` audit event per sandbox on
//! the thread, never inferring a start image the owner did not report.
use super::*;
use serde::{Deserialize, Serialize};

const ACTION: &str = "thread.start_image";
/// The longest image reference Studio keeps.
const MAX_REFERENCE: usize = 512;

/// Access's report, `x-system-start-image`.
#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "source", rename_all = "kebab-case", deny_unknown_fields)]
enum Report {
    Snapshot { image: String },
    Operator { image: String },
    ThreadImage { image: String, reason: Fallback },
}

/// Why a project-template sandbox started on the plain thread image.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Fallback {
    NoSnapshot,
    StaleBase,
    OtherProject,
    NoSnapshotRepository,
    NotDigestPinned,
    OutsideRepository,
    BaseNotPinned,
    ThreadImageNotPinned,
    Unverified,
}

/// What the owner sends as `startImage` on an activation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Forwarded {
    report: Report,
    #[serde(default)]
    promoted: bool,
}

/// The thread whose sandbox is being activated.
pub(super) struct Activated<'a> {
    pub org: Uuid,
    pub project: Uuid,
    pub thread: Uuid,
    pub sandbox: &'a str,
    pub generation: i64,
}

/// Whether `image` is a snapshot of `project`: its repository ends in the
/// project's UUID, as access requires of every served record.
fn of_project(image: &str, project: Uuid) -> bool {
    image
        .rsplit_once("@sha256:")
        .and_then(|(repository, _)| repository.rsplit_once('/'))
        .is_some_and(|(_, name)| name == project.hyphenated().to_string())
}

/// The event data for a valid report on `activated`'s thread, or `None` for a
/// report that is malformed or names another project's snapshot.
fn data(activated: &Activated<'_>, input: &Value) -> Option<Value> {
    let Forwarded { report, promoted } = serde_json::from_value(input.clone()).ok()?;
    let (source, image, reason) = match report {
        Report::Snapshot { image } => ("snapshot", image, None),
        Report::Operator { image } => ("operator", image, None),
        Report::ThreadImage { image, reason } => ("thread-image", image, Some(reason)),
    };
    if image.is_empty() || image.len() > MAX_REFERENCE {
        return None;
    }
    if source == "snapshot" && !of_project(&image, activated.project) {
        return None;
    }
    Some(json!({
        "sandboxId": activated.sandbox, "generation": activated.generation,
        "source": source, "image": image, "reason": reason, "promoted": promoted,
    }))
}

/// Records the start image the owner forwarded with an activation, once per
/// sandbox. A missing or invalid report records nothing and never fails the
/// activation: the line is information, not part of placement.
pub(super) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    activated: &Activated<'_>,
    input: Option<&Value>,
) -> AppResult<()> {
    let Some(input) = input.filter(|input| !input.is_null()) else {
        return Ok(());
    };
    let Some(mut data) = data(activated, input) else {
        tracing::warn!(thread = %activated.thread, "ignored an invalid sandbox start image report");
        return Ok(());
    };
    let project: Option<(String,)> = sqlx::query_as("SELECT name FROM projects WHERE id=$1")
        .bind(activated.project)
        .fetch_optional(&mut **tx)
        .await?;
    data["projectName"] = json!(project.map(|(name,)| name));
    if data["source"] == "snapshot" {
        // The record that produced the image, while it is still current.
        let commit = sqlx::query_scalar::<_, String>(
            "SELECT current_source_commit FROM project_snapshots WHERE project_id=$1 AND current_image=$2 LIMIT 1",
        )
        .bind(activated.project)
        .bind(data["image"].as_str())
        .fetch_optional(&mut **tx)
        .await?;
        let repository = match commit {
            Some(_) => first_repository(tx, activated.project).await?,
            None => None,
        };
        data["sourceCommit"] = json!(commit);
        data["repository"] = json!(repository);
    }
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data)
         SELECT $1,NULL,$2,$3,$4
         WHERE NOT EXISTS (SELECT 1 FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND data->>'sandboxId'=$5)",
    )
    .bind(activated.org)
    .bind(activated.thread)
    .bind(ACTION)
    .bind(&data)
    .bind(activated.sandbox)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The name of the project's first linked repository, the one a snapshot is
/// built from (see `crate::source::project_sources`). It reads through the
/// activation transaction: a second pool connection while the transaction holds
/// the environment row could wait forever when the pool is exhausted.
async fn first_repository(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
) -> AppResult<Option<String>> {
    let our_git = sqlx::query_scalar::<_, String>(
        "SELECT s.full_name FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id
         WHERE s.project_id=$1 AND s.selected AND p.state='active' AND p.library_id='our-git'
         ORDER BY s.created_at,s.full_name LIMIT 1",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?;
    if our_git.is_some() {
        return Ok(our_git);
    }
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT full_name FROM project_repositories WHERE project_id=$1 ORDER BY added_at,full_name LIMIT 1",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Every start image recorded on `thread`, oldest first, with `at`.
pub(super) async fn list(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Value>> {
    let rows: Vec<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY id",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(mut data, at)| {
            data["at"] = json!(at);
            data
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: Uuid = Uuid::from_u128(0x0123_4567_89ab_4def_8123_4567_89ab_cdef);

    fn activated() -> Activated<'static> {
        Activated {
            org: Uuid::nil(),
            project: PROJECT,
            thread: Uuid::nil(),
            sandbox: "sandbox-1",
            generation: 2,
        }
    }

    fn snapshot(project: Uuid) -> String {
        format!(
            "registry.example/snapshots/tenant-a/{project}@sha256:{}",
            "1".repeat(64)
        )
    }

    #[test]
    fn every_access_decision_becomes_event_data() {
        let thread = format!("registry.example/thread-minion@sha256:{}", "c".repeat(64));
        for (report, source, reason) in [
            (
                json!({"source": "snapshot", "image": snapshot(PROJECT)}),
                "snapshot",
                Value::Null,
            ),
            (
                json!({"source": "operator", "image": thread}),
                "operator",
                Value::Null,
            ),
            (
                json!({"source": "thread-image", "image": thread, "reason": "no-snapshot"}),
                "thread-image",
                json!("no-snapshot"),
            ),
            (
                json!({"source": "thread-image", "image": thread, "reason": "stale-base"}),
                "thread-image",
                json!("stale-base"),
            ),
            (
                json!({"source": "thread-image", "image": thread, "reason": "not-digest-pinned"}),
                "thread-image",
                json!("not-digest-pinned"),
            ),
            (
                json!({"source": "thread-image", "image": thread, "reason": "outside-repository"}),
                "thread-image",
                json!("outside-repository"),
            ),
        ] {
            let data = data(&activated(), &json!({"report": report, "promoted": true}))
                .expect("valid report");
            assert_eq!(
                (
                    data["source"].clone(),
                    data["reason"].clone(),
                    data["image"].clone()
                ),
                (json!(source), reason, report["image"].clone())
            );
            assert_eq!(data["sandboxId"], "sandbox-1");
            assert_eq!(data["promoted"], true);
        }
    }

    #[test]
    fn malformed_reports_and_other_projects_snapshots_are_dropped() {
        let other = Uuid::from_u128(7);
        for report in [
            json!({"source": "snapshot", "image": snapshot(other)}),
            json!({"source": "snapshot", "image": "registry.example/snapshots/tenant-a/x:latest"}),
            json!({"source": "thread-image", "image": "x"}),
            json!({"source": "thread-image", "image": "x", "reason": "a-guess"}),
            json!({"source": "elsewhere", "image": "x"}),
            json!({"source": "snapshot", "image": ""}),
            json!({"source": "snapshot", "image": snapshot(PROJECT), "extra": 1}),
        ] {
            assert_eq!(
                data(&activated(), &json!({"report": report})),
                None,
                "{report}"
            );
        }
        assert_eq!(data(&activated(), &json!("snapshot")), None);
    }
}
