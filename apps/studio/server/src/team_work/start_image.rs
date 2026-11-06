//! Standard thread image provenance. Historical events remain readable as evidence.
use super::*;
use serde::{Deserialize, Serialize};

const ACTION: &str = "thread.start_image";
/// The longest image reference Studio keeps.
const MAX_REFERENCE: usize = 512;

/// Access's report, `x-system-start-image`.
#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "source", rename_all = "kebab-case", deny_unknown_fields)]
enum Report {
    ThreadImage { image: String, reason: Fallback },
}

/// Why a project-template sandbox started on the plain thread image.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Fallback {
    StandardImage,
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

/// Validate the standard image report before storing thread provenance.
fn data(activated: &Activated<'_>, input: &Value) -> Option<Value> {
    let Forwarded { report, promoted } = serde_json::from_value(input.clone()).ok()?;
    let (source, image, reason) = match report {
        Report::ThreadImage { image, reason } => ("thread-image", image, Some(reason)),
    };
    if image.is_empty() || image.len() > MAX_REFERENCE {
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

/// Owner-observed preparation is evidence only; it never grants artifact access.
pub(super) async fn record_preparation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    thread: Uuid,
    generation: i64,
    sandbox: &str,
    input: &Value,
) -> AppResult<()> {
    if !matches!(
        input["status"].as_str(),
        Some("reused" | "installing_normally" | "preparing" | "failed")
    ) || input.to_string().len() > 65536
    {
        return Ok(());
    }
    let data = json!({"sandboxId":sandbox,"generation":generation,"preparation":input});
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) SELECT $1,NULL,$2,'thread.dependency_preparation',$3 WHERE NOT EXISTS(SELECT 1 FROM audit_events WHERE resource_id=$2 AND action='thread.dependency_preparation' AND data->>'sandboxId'=$4)")
        .bind(org).bind(thread).bind(data).bind(sandbox).execute(&mut **tx).await?;
    Ok(())
}

/// Every start image recorded on `thread`, oldest first, with `at`.
pub(super) async fn list(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Value>> {
    let rows: Vec<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT e.data || jsonb_build_object('dependencyPreparation',(SELECT p.data->'preparation' FROM audit_events p WHERE p.org_id=e.org_id AND p.resource_id=e.resource_id AND p.action='thread.dependency_preparation' AND p.data->>'sandboxId'=e.data->>'sandboxId' ORDER BY p.id DESC LIMIT 1)),e.created_at FROM audit_events e WHERE e.org_id=$1 AND e.resource_id=$2 AND e.action=$3 ORDER BY e.id",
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

    #[test]
    fn standard_image_provenance_is_validated() {
        let report = json!({"source":"thread-image", "image":"registry.example/thread@sha256:abc", "reason":"standard-image"});
        let stored = data(&activated(), &json!({"report":report})).unwrap();
        assert_eq!(stored["reason"], "standard-image");
        assert_eq!(stored["sandboxId"], "sandbox-1");
        assert!(
            data(
                &activated(),
                &json!({"report":{"source":"snapshot","image":"old"}})
            )
            .is_none()
        );
        assert!(
            data(
                &activated(),
                &json!({"report":{"source":"thread-image","image":"","reason":"standard-image"}})
            )
            .is_none()
        );
    }
}
