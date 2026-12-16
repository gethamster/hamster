//! Diagnostic callbacks stay within the executing project's existing authority.
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    operation_id: String,
    action: String,
    investigation_id: Option<Uuid>,
    payload: Value,
}

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Input = serde_json::from_value(args)
        .map_err(|_| AppError::Invalid("Provide a bounded Signals investigation action.".into()))?;
    if !valid_operation_id(&input.operation_id) {
        return Err(AppError::Invalid(
            "Provide a stable Signals operation ID.".into(),
        ));
    }
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let target = context.resource_id.ok_or(AppError::Forbidden)?;
    state
        .authz
        .check(context.actor_id, context.organization_id, target, "execute")
        .await?;
    for actor in context
        .audience
        .iter()
        .chain(std::iter::once(&context.actor_id))
    {
        state
            .authz
            .check(*actor, context.organization_id, project, "read")
            .await?;
    }
    let (tenant, backend) =
        crate::integrations::telemetry_scope(&state.pool, context.organization_id, project)
            .await
            .map_err(|error| match error {
                AppError::NotFound => AppError::Forbidden,
                error => error,
            })?;
    let client = crate::integrations::clients::Clients::configured(context.organization_id)?
        .within_signals_project(project);
    if client.uses_private_signals(&backend, &tenant)?
        && !crate::chat::audience::execution_context_allows_platform(state, context).await
    {
        return Err(AppError::NotFound);
    }
    if input.action == "errors" {
        let query = error_query(&input.payload)?;
        let query = query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        return client
            .signals_read_query(&backend, &tenant, &["v1", "telemetry", "errors"], &query)
            .await;
    }
    let mut path = vec!["v1".to_string(), "investigations".to_string()];
    match input.action.as_str() {
        "claim" => {
            if input.investigation_id.is_some_and(|id| {
                input.payload["investigation_id"].as_str() != Some(id.to_string().as_str())
            }) {
                return Err(AppError::Forbidden);
            };
            path.push("claim".into());
        }
        "query" | "complete" => {
            path.push(
                input
                    .investigation_id
                    .ok_or(AppError::Forbidden)?
                    .to_string(),
            );
            path.push(
                if input.action == "query" {
                    "tools"
                } else {
                    "results"
                }
                .into(),
            );
        }
        _ => return Err(AppError::Forbidden),
    }
    let request = serde_json::json!({"action":&input.action,
        "investigationId":input.investigation_id,"payload":&input.payload});
    let operation = format!("signals.{}", input.action);
    let confirmed = crate::integrations::operations::begin(
        state,
        context.organization_id,
        target,
        context.actor_id,
        &input.operation_id,
        &operation,
        &request,
    )
    .await?;
    let lease = match confirmed {
        crate::integrations::operations::Reservation::Complete(receipt)
            if input.action == "complete" =>
        {
            return Ok(receipt);
        }
        crate::integrations::operations::Reservation::Complete(_) => None,
        crate::integrations::operations::Reservation::Held(lease) => Some(lease),
    };
    let result = client
        .signals_diagnosis(
            &backend,
            &tenant,
            &path.iter().map(String::as_str).collect::<Vec<_>>(),
            &input.operation_id,
            &input.payload,
        )
        .await;
    // Keep lifecycle acknowledgements durable. Query receipts retain only their
    // evidence identity; raw telemetry remains in its retention-owned store.
    if let Some(lease) = &lease {
        let recorded = result
            .as_ref()
            .ok()
            .map(|value| Ok(recorded_receipt(&input.action, value)));
        crate::integrations::operations::finish(
            state,
            context.organization_id,
            context.actor_id,
            &input.operation_id,
            lease,
            recorded.as_ref().unwrap_or(&result),
        )
        .await?;
    }
    result
}

fn error_query(payload: &Value) -> AppResult<Vec<(String, String)>> {
    let fields = payload
        .as_object()
        .ok_or_else(|| AppError::Invalid("Provide Signals error filters.".into()))?;
    fields
        .iter()
        .map(|(key, value)| {
            let value = value.as_str().filter(|value| value.len() <= 2048);
            if !matches!(
                key.as_str(),
                "start"
                    | "end"
                    | "scope"
                    | "environment"
                    | "service"
                    | "operation"
                    | "fingerprint"
                    | "cohort"
                    | "track"
                    | "code"
                    | "error_id"
                    | "cursor"
            ) || value.is_none()
            {
                return Err(AppError::Invalid(
                    "Choose a supported Signals error filter.".into(),
                ));
            }
            Ok((key.clone(), value.unwrap_or_default().to_owned()))
        })
        .collect()
}

fn recorded_receipt(action: &str, value: &Value) -> Value {
    if action == "query" {
        serde_json::json!({"evidence_id":value["evidence_id"]})
    } else {
        value.clone()
    }
}

fn valid_operation_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_receipts_do_not_duplicate_raw_telemetry() {
        let result = serde_json::json!({"evidence_id":"query-1", "result":{"body":"private"}});
        assert_eq!(
            super::recorded_receipt("query", &result),
            serde_json::json!({"evidence_id":"query-1"})
        );
        assert_eq!(super::recorded_receipt("complete", &result), result);
    }
    #[test]
    fn operation_ids_match_the_signals_contract() {
        for id in [
            "query-logs-1",
            "claim:stable_2",
            "ef5e3f71-8f35-4f96-88ac-48af7fc1642c",
        ] {
            assert!(super::valid_operation_id(id));
        }
        for id in ["", " invalid", "../query", "query/1", "é", &"x".repeat(129)] {
            assert!(!super::valid_operation_id(id));
        }
        let filters = super::error_query(&serde_json::json!({
            "scope": "system",
            "error_id": "err-abc-123"
        }))
        .unwrap();
        assert!(
            filters
                .iter()
                .any(|(k, v)| k == "error_id" && v == "err-abc-123")
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_private_signals_investigate_refuses_external_chat_origin()
    -> anyhow::Result<()> {
        use crate::{
            error::AppError,
            intelligence::ExecutionContext,
            system_mcp::events::tests::{member, state_for},
        };
        use serde_json::json;
        use uuid::Uuid;

        const CHILD: &str = "STUDIO_SIGNALS_INVESTIGATE_ORIGIN_TEST_CHILD";
        let test_name = "telemetry_investigation::tests::postgres_private_signals_investigate_refuses_external_chat_origin";
        if std::env::var(CHILD).as_deref() != Ok(test_name) {
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([test_name, "--exact", "--ignored", "--nocapture"])
                .env(CHILD, test_name)
                .env_remove("STUDIO_BACKEND_CREDENTIALS_JSON")
                .env_remove("STUDIO_SIGNALS_URL")
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("signals_investigate_origin", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Signals owner").await?;
            let shared_project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Shared','shared-proj','tenant-events','shared-backend')")
                .bind(shared_project).bind(owner.org_id).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
                .bind(shared_project).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;

            let credentials = json!({
                "project-events": {
                    "organizationId": owner.org_id,
                    "tenantId": "tenant-events",
                    "signalsConnection": {
                        "studioProjectId": owner.project_id,
                        "url": "http://untrusted.example.test/",
                        "token": "platform-operator"
                    }
                },
                "shared-backend": {
                    "organizationId": owner.org_id,
                    "tenantId": "tenant-events",
                    "signalsToken": "shared-token"
                }
            });
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string());
                std::env::set_var("STUDIO_SIGNALS_URL", "http://127.0.0.1:1");
                std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
                std::env::set_var(
                    "STUDIO_HARNESS_SERVICE_SECRET",
                    "signals-investigate-origin-fixture-secret-long-enough",
                );
            }

            let ext_conv = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                .bind(ext_conv).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,'slack-ext-ask','system-agent')")
                .bind(ext_conv).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external) VALUES($1,$2,'slack-ext-ask',ARRAY[$2],true)")
                .bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;

            let web_conv = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                .bind(web_conv).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,'studio-web-ask','system-agent')")
                .bind(web_conv).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;

            let args = json!({
                "operationId": "op-errors-1",
                "action": "errors",
                "payload": {"scope": "system"}
            });
            let ctx = |project_id: Uuid, conversation_id: Option<Uuid>| ExecutionContext {
                organization_id: owner.org_id,
                actor_id: owner.actor_id,
                initiating_actor_id: owner.actor_id,
                conversation_id,
                audience: vec![owner.actor_id],
                project_id: Some(project_id),
                resource_id: Some(project_id),
                policy_revision: 1,
                external_grant_id: None,
                capabilities: vec!["signals.investigate".into()],
            };

            // Private-Signals project + external ask -> NotFound before any Signals call
            let ext_res = super::execute(&state, &ctx(owner.project_id, Some(ext_conv)), args.clone()).await;
            assert!(
                matches!(ext_res, Err(AppError::NotFound)),
                "external ask on private-Signals project must return NotFound, got {ext_res:?}"
            );

            // Private-Signals project + Studio web -> passes guard (reaches transport validation)
            let web_res = super::execute(&state, &ctx(owner.project_id, Some(web_conv)), args.clone()).await;
            assert!(
                matches!(&web_res, Err(AppError::Unavailable(m)) if m == "Backend transport must be HTTPS or private loopback."),
                "Studio web on private-Signals project must pass guard, got {web_res:?}"
            );

            // Shared-Signals (tenant) project + external ask -> behaves as before (not intercepted by guard)
            let shared_res = super::execute(&state, &ctx(shared_project, Some(ext_conv)), args).await;
            assert!(
                matches!(&shared_res, Err(AppError::Invalid(m)) if m.contains("Product telemetry")),
                "shared-Signals project stays on its existing scope path, got {shared_res:?}"
            );

            // Private-Signals project + external ask on signals.inspect -> NotFound before Signals call
            let thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'T','B','delivery')")
                .bind(thread).execute(&pool).await?;
            let inspect_res = crate::integrations::inspect_signals(
                &state,
                &ctx(owner.project_id, Some(ext_conv)),
                thread,
            )
            .await;
            assert!(
                matches!(inspect_res, Err(AppError::NotFound)),
                "external ask on signals.inspect with private Signals must return NotFound, got {inspect_res:?}"
            );
            Ok(())
        })
        .await
    }
}
