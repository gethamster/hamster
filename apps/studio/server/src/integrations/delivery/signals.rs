//! Owning Signals reads. Finding discovery grants no repair or release authority.
use super::*;
#[path = "signals_events.rs"]
mod event_ingress;
pub(crate) use event_ingress::{
    signal_event_matches, signal_event_page, signal_event_ref, signal_trigger_binding,
};

pub async fn inspect_signals(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    id: Uuid,
) -> AppResult<Value> {
    let scope = scope(state, context.actor_id, id, "read").await?;
    if scope.org != context.organization_id {
        return Err(AppError::Forbidden);
    }
    let clients = Clients::configured(scope.org)?;
    let mut audience = context.audience.clone();
    audience.push(context.actor_id);
    audience.sort_unstable();
    audience.dedup();
    context_live(state, context).await?;
    let findings = discover(state, &scope, &clients, &audience).await?;
    context_live(state, context).await?;
    let sources = revisions::source_ids(&authorize(state, &scope, &audience).await?)?
        .into_iter()
        .map(|id| json!({"sourceResourceId":id}))
        .collect::<Vec<_>>();
    Ok(json!({"threadId":id,"sources":sources,"backend":{"findings":findings}}))
}

// Use fresh read-only checks: dispatcher execution already holds organization
// locks on its own connection, so nesting a mutation proof would self-deadlock.
async fn context_live(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
) -> AppResult<()> {
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(context.organization_id)
        .fetch_one(&state.pool)
        .await?;
    if revision != context.policy_revision {
        return Err(AppError::Forbidden);
    }
    if let Some(grant) = context.automation_grant_id {
        let row = sqlx::query("SELECT target_id,action,issuer_id FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 AND executor_id=$3 AND audience=$4 AND revoked_at IS NULL AND expires_at>now()")
            .bind(grant).bind(context.organization_id).bind(context.actor_id).bind(&context.audience)
            .fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
        let target: Uuid = row.get("target_id");
        if context.resource_id != Some(target) {
            return Err(AppError::Forbidden);
        }
        let permission =
            crate::intelligence::coordination::permission(&row.get::<String, _>("action"))?;
        state
            .authz
            .check(
                context.actor_id,
                context.organization_id,
                target,
                permission,
            )
            .await?;
        let valid: bool =
            sqlx::query_scalar("SELECT authz_permission_valid($1,$2,$3,$4,true,ARRAY[]::uuid[])")
                .bind(context.organization_id)
                .bind(row.get::<Uuid, _>("issuer_id"))
                .bind(target)
                .bind(permission)
                .fetch_one(&state.pool)
                .await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}

async fn authorize(state: &AppState, scope: &Scope, audience: &[Uuid]) -> AppResult<Value> {
    let evidence = sqlx::query_scalar::<_, Value>(
        "SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2",
    )
    .bind(scope.id)
    .bind(scope.org)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_else(|| json!({}));
    for actor in audience {
        state
            .authz
            .check(*actor, scope.org, scope.id, "read")
            .await?;
        for source in revisions::source_ids(&evidence)? {
            state.authz.check(*actor, scope.org, source, "read").await?;
        }
    }
    Ok(evidence)
}

fn scoped(item: &Value, scope: &Scope) -> bool {
    item["thread_id"] == scope.id.to_string()
        && item["project_id"] == scope.backend_project
        && item["tenant_id"] == scope.tenant
        && item["id"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

fn source_versions<'a>(
    item: &Value,
    scope: &Scope,
    evidence: &'a Value,
    history: &'a Value,
) -> Option<&'a Vec<Value>> {
    let Some(validation) = item["source_ref"]
        .as_str()
        .and_then(|s| s.strip_prefix(&format!("foundry:{}:checkpoint:", scope.id)))
    else {
        return evidence["artifactVersions"].as_array();
    };
    history["backendVersions"]
        .as_array()
        .and_then(|versions| versions.iter().find(|v| v["id"] == validation))
        .and_then(|v| v["artifactVersions"].as_array())
        .or_else(|| {
            (evidence["inputCheckpointValidationId"] == validation)
                .then(|| evidence["artifactVersions"].as_array())
                .flatten()
        })
}

async fn visible(
    state: &AppState,
    scope: &Scope,
    audience: &[Uuid],
    item: &Value,
    evidence: &Value,
    history: &Value,
) -> AppResult<bool> {
    let source = item["source_ref"].as_str().ok_or(AppError::Forbidden)?;
    if source.starts_with("foundry:")
        && source != format!("foundry:{}", scope.id)
        && source
            != format!(
                "foundry:{}:run:{}",
                scope.id,
                item["run_id"].as_str().unwrap_or("")
            )
        && !source.starts_with(&format!("foundry:{}:checkpoint:", scope.id))
    {
        return Ok(false);
    }
    let Some(_) = item["source_ref"]
        .as_str()
        .and_then(|s| s.strip_prefix(&format!("foundry:{}:checkpoint:", scope.id)))
    else {
        return Ok(true);
    };
    let versions = source_versions(item, scope, evidence, history);
    let Some(versions) = versions else {
        return Ok(false);
    };
    for version in versions {
        let Some(id) = version["documentId"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            return Ok(false);
        };
        for actor in audience {
            if state
                .authz
                .check(*actor, scope.org, id, "read")
                .await
                .is_err()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) async fn discover(
    state: &AppState,
    scope: &Scope,
    clients: &Clients,
    audience: &[Uuid],
) -> AppResult<Vec<Value>> {
    authorize(state, scope, audience).await?;
    let response = clients
        .signals_read(&scope.backend_project, &scope.tenant, &["v1", "findings"])
        .await?;
    let items = response["items"]
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Signals returned no finding collection.".into()))?;
    if items.iter().filter(|item| scoped(item, scope)).count() > 100 {
        return Err(AppError::Unavailable(
            "Signals returned too many findings for this thread.".into(),
        ));
    }
    let history: Value = sqlx::query_scalar("SELECT data FROM resources WHERE id=$1 AND org_id=$2")
        .bind(scope.id)
        .bind(scope.org)
        .fetch_one(&state.pool)
        .await?;
    let evidence = authorize(state, scope, audience).await?;
    let current_run = sqlx::query_scalar::<_, String>(
        "SELECT run_id FROM backend_runs WHERE thread_id=$1 AND org_id=$2",
    )
    .bind(scope.id)
    .bind(scope.org)
    .fetch_optional(&state.pool)
    .await?;
    let mut findings = Vec::new();
    for item in items.iter().filter(|item| scoped(item, scope)) {
        if current_run.as_ref().is_some_and(|run| {
            item["run_id"]
                .as_str()
                .is_some_and(|owner_run| !owner_run.is_empty() && owner_run != run)
        }) {
            continue;
        }
        if !visible(state, scope, audience, item, &evidence, &history).await? {
            continue;
        }
        let finding_id = item["id"].as_str().ok_or(AppError::Forbidden)?;
        let mut finding = item.clone();
        finding["artifactVersions"] = json!(source_versions(item, scope, &evidence, &history));
        match clients
            .signals_read(
                &scope.backend_project,
                &scope.tenant,
                &["v1", "findings", finding_id, "resolutions"],
            )
            .await
        {
            Ok(resolutions)
                if resolutions["items"].as_array().is_some_and(|items| {
                    items.iter().all(|r| {
                        r["tenant_id"] == scope.tenant
                            && r["project_id"] == scope.backend_project
                            && r["thread_id"] == scope.id.to_string()
                            && r["finding_id"] == finding_id
                    })
                }) =>
            {
                let receipts = resolutions["items"].as_array().unwrap();
                finding["resolutions"] = json!(receipts);
                finding["status"] = json!(if receipts.is_empty() {
                    "open"
                } else {
                    "resolved"
                });
            }
            _ => {
                finding["status"] = json!("unknown");
                finding["resolutionStatus"] = json!("unavailable");
            }
        }
        findings.push(finding);
    }
    // Recheck the source closure after all awaited owner reads, before publication.
    let evidence = authorize(state, scope, audience).await?;
    let mut authorized = Vec::new();
    for item in findings {
        if visible(state, scope, audience, &item, &evidence, &history).await? {
            authorized.push(item);
        }
    }
    Ok(authorized)
}

fn requested_ids(payload: &Value) -> AppResult<Vec<Uuid>> {
    let Some(value) = payload.get("findingIds") else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .filter(|v| v.len() <= 20)
        .ok_or_else(|| AppError::Invalid("Choose at most 20 exact finding IDs.".into()))?;
    let mut ids = Vec::new();
    for value in values {
        let id = value
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| AppError::Invalid("Choose exact finding IDs.".into()))?;
        if ids.contains(&id) {
            return Err(AppError::Invalid("Finding IDs must be unique.".into()));
        }
        ids.push(id);
    }
    Ok(ids)
}

fn repair_ref(item: &Value, scope: &Scope, run: &str, validation: &str) -> AppResult<Value> {
    let checkpoint = format!("foundry:{}:checkpoint:{validation}", scope.id);
    let run_ref = format!("foundry:{}:run:{run}", scope.id);
    if !scoped(item, scope)
        || item["run_id"] != run
        || ![
            checkpoint.as_str(),
            run_ref.as_str(),
            &format!("foundry:{}", scope.id),
        ]
        .contains(&item["source_ref"].as_str().unwrap_or(""))
        || item["status"] != "open"
        || !item["artifactVersions"].is_array()
    {
        return Err(AppError::Conflict(
            "Choose an open finding for this exact Run and revision with readable source evidence."
                .into(),
        ));
    }
    Ok(
        json!({"id":item["id"],"source_ref":item["source_ref"],"run_id":item["run_id"],
        "thread_id":item["thread_id"],"project_id":item["project_id"],"tenant_id":item["tenant_id"],
        "validation_id":validation,"artifactVersions":item["artifactVersions"]}),
    )
}

pub(super) async fn feedback_refs(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    run: &str,
    validation: &str,
) -> AppResult<Vec<Value>> {
    let ids = requested_ids(payload)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let findings = discover(state, scope, clients, &[actor]).await?;
    ids.iter()
        .map(|id| {
            let item = findings
                .iter()
                .find(|f| f["id"] == id.to_string())
                .ok_or(AppError::Forbidden)?;
            repair_ref(item, scope, run, validation)
        })
        .collect()
}

pub(super) async fn revalidate_feedback_refs(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    run: &str,
    request: &Value,
) -> AppResult<()> {
    let Some(refs) = request.pointer("/refs/findings") else {
        return Ok(());
    };
    let refs = refs
        .as_array()
        .filter(|r| r.len() <= 20)
        .ok_or(AppError::Forbidden)?;
    if refs.is_empty() {
        return Ok(());
    }
    if request["task"] != run || request.pointer("/refs/run_id") != Some(&json!(run)) {
        return Err(AppError::Forbidden);
    }
    authorize(state, scope, &[actor]).await?;
    let response = clients
        .signals_read(&scope.backend_project, &scope.tenant, &["v1", "findings"])
        .await?;
    let findings = response["items"].as_array().ok_or(AppError::Forbidden)?;
    for original in refs {
        let item = findings
            .iter()
            .find(|item| item["id"] == original["id"])
            .ok_or(AppError::Forbidden)?;
        // A retry retains the original revision and IDs, even if the repair has
        // progressed or resolved. It never retargets the saved owning operation.
        if original["run_id"] != run
            || !scoped(original, scope)
            || [
                "source_ref",
                "run_id",
                "thread_id",
                "project_id",
                "tenant_id",
            ]
            .iter()
            .any(|key| original[*key] != item[*key])
        {
            return Err(AppError::Forbidden);
        }
        for source in
            revisions::source_ids(&json!({"artifactVersions":original["artifactVersions"]}))?
        {
            state.authz.check(actor, scope.org, source, "read").await?;
        }
    }
    authorize(state, scope, &[actor]).await?;
    Ok(())
}

#[cfg(test)]
#[path = "signals_smoke.rs"]
mod smoke;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repair_references_reject_foreign_stale_and_resolved_findings() {
        let scope = Scope {
            org: Uuid::new_v4(),
            id: Uuid::new_v4(),
            project: Uuid::new_v4(),
            tenant: "tenant".into(),
            backend_project: "project".into(),
        };
        let finding = json!({"id":Uuid::new_v4(),"thread_id":scope.id,"project_id":"project","tenant_id":"tenant",
            "run_id":"run","source_ref":format!("foundry:{}:checkpoint:validation",scope.id),"status":"open","artifactVersions":[]});
        let original = repair_ref(&finding, &scope, "run", "validation").unwrap();
        assert_eq!(original["source_ref"], finding["source_ref"]);
        assert!(repair_ref(&finding, &scope, "run", "new-validation").is_err());
        for (key, value) in [
            ("thread_id", json!(Uuid::new_v4())),
            ("project_id", json!("foreign")),
            ("run_id", json!("other")),
            ("status", json!("resolved")),
            ("status", json!("unknown")),
        ] {
            let mut changed = finding.clone();
            changed[key] = value;
            assert!(repair_ref(&changed, &scope, "run", "validation").is_err());
        }
        assert!(requested_ids(&json!({"findingIds":[finding["id"],finding["id"]]})).is_err());
    }
}
