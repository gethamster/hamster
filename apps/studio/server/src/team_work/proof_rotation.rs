//! Explicit owner maintenance: one request UUID is one replacement binding.
use super::*;

pub(super) struct Rotation {
    pub binding: Uuid,
    pub reason: String,
}

impl Rotation {
    /// A read under the locked environment row. Only a later generation can
    /// prove that an older in-flight CAS can never commit after this response.
    pub async fn status(
        tx: &mut sqlx::PgConnection,
        workspace: bool,
        subject: Uuid,
        current: i64,
        input: &Value,
    ) -> AppResult<Value> {
        let request = id(input, "requestId")?;
        let expected = input["expectedGeneration"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(|| AppError::Invalid("Provide the expected generation.".into()))?;
        let (table, field) = if workspace {
            ("team_workspace_bindings", "project_id")
        } else {
            ("team_delivery_bindings", "thread_id")
        };
        let binding: Option<Uuid> = sqlx::query_scalar(&format!(
            "SELECT id FROM {table} WHERE {field}=$1 AND generation=$2 AND state='active'"
        ))
        .bind(subject)
        .bind(current)
        .fetch_optional(&mut *tx)
        .await?;
        let status = if binding == Some(request) {
            "current"
        } else if current > expected {
            "superseded"
        } else {
            "unapplied"
        };
        Ok(
            json!({"requestId":request,"state":status,"currentGeneration":current,"currentBindingId":binding}),
        )
    }
    /// The enclosing environment row is locked by the ordinary lifecycle handler.
    /// Replays must still name the same previous binding and exact current successor.
    pub async fn check(
        tx: &mut sqlx::PgConnection,
        workspace: bool,
        subject: Uuid,
        current: i64,
        phase: &str,
        input: &Value,
    ) -> AppResult<Self> {
        let binding = id(input, "requestId")?;
        let previous = id(input, "expectedBindingId")?;
        let expected = input["expectedGeneration"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(|| AppError::Invalid("Provide the expected generation.".into()))?;
        let next = expected.checked_add(1).ok_or(AppError::Forbidden)?;
        if binding == previous || input["generation"].as_i64() != Some(next) {
            return Err(AppError::Conflict(
                "The proof rotation must advance one generation.".into(),
            ));
        }
        let sandbox = text(input, "sandboxId", 256)?;
        let name = text(input, "sandboxName", 256)?;
        let route = text(input, "routeUrl", 256)?;
        let (table, field) = if workspace {
            ("team_workspace_bindings", "project_id")
        } else {
            ("team_delivery_bindings", "thread_id")
        };
        // Binding identities are used across both principal lookup tables. Serialize
        // equal request IDs even when two different environment rows are locked.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(binding.to_string())
            .execute(&mut *tx)
            .await?;
        let reason = format!("proof_rotation:{binding}");
        let previous = sqlx::query(&format!(
            "SELECT state,revoke_reason FROM {table} WHERE id=$1 AND {field}=$2 AND generation=$3 AND sandbox_id=$4 AND sandbox_name=$5 AND route_url=$6"
        )).bind(previous).bind(subject).bind(expected).bind(sandbox).bind(name).bind(route)
            .fetch_optional(&mut *tx).await?.ok_or(AppError::Conflict("The expected binding is no longer current.".into()))?;
        let replay = current == next
            && previous.get::<String, _>("state") == "revoked"
            && previous
                .get::<Option<String>, _>("revoke_reason")
                .as_deref()
                == Some(&reason);
        let initial = current == expected && previous.get::<String, _>("state") == "active";
        if !matches!(phase, "active" | "starting") || (!initial && !replay) {
            return Err(AppError::Conflict(
                "The expected binding is no longer current.".into(),
            ));
        }
        if replay {
            let exists: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS(SELECT 1 FROM {table} WHERE id=$1 AND {field}=$2 AND generation=$3 AND sandbox_id=$4 AND sandbox_name=$5 AND route_url=$6 AND state='active')"
            )).bind(binding).bind(subject).bind(next).bind(sandbox).bind(name).bind(route)
                .fetch_one(&mut *tx).await?;
            if !exists {
                return Err(AppError::Conflict(
                    "The proof rotation was superseded.".into(),
                ));
            }
        } else {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_delivery_bindings WHERE id=$1 UNION ALL SELECT 1 FROM team_workspace_bindings WHERE id=$1)")
                    .bind(binding)
                    .fetch_one(&mut *tx)
                    .await?;
            if exists {
                return Err(AppError::Conflict(
                    "The proof rotation request was already used.".into(),
                ));
            }
        }
        Ok(Self { binding, reason })
    }
}
