//! Freeze effective project values before creating a delivery generation.
use super::*;
use std::collections::BTreeMap;

pub(super) fn delivery_name_allowed(name: &str) -> bool {
    ![
        "SYSTEM_",
        "STUDIO_",
        "ADAM_",
        "LD_",
        "DYLD_",
        "GIT_",
        "GITHUB_",
        "OUR_GIT_",
        "OPENAI_",
        "ANTHROPIC_",
        "CLAUDE_",
        "CODEX_",
        "CURSOR_",
        "OPENROUTER_",
        "TUARA_",
        "AWS_",
        "GOOGLE_",
        "VERTEX_",
        "AZURE_",
        "NODE_",
        "PYTHON",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
        && ![
            "PATH",
            "HOME",
            "SHELL",
            "ENV",
            "BASH_ENV",
            "CODEX_ACCOUNT_ID",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
        ]
        .contains(&name)
}

pub(crate) async fn delivery_snapshot(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: &str,
) -> AppResult<Value> {
    if environment.len() > 128
        || !environment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(AppError::Invalid(
            "Studio cannot use this delivery environment. Reload the page and try again.".into(),
        ));
    }
    // Choose the environment override before applying consumer permissions. An
    // unbound override must not expose the corresponding project default.
    let rows = sqlx::query("WITH effective AS (SELECT DISTINCT ON (name) id,name,kind,value,consumers,revision FROM project_variables WHERE project_id=$1 AND environment IN ('',$2) ORDER BY name,(environment=$2) DESC) SELECT id,name,kind,value,revision FROM effective WHERE 'delivery'=ANY(consumers) ORDER BY name LIMIT 257")
        .bind(project).bind(environment).fetch_all(conn).await?;
    if rows.len() > 256 {
        return Err(AppError::Invalid(
            "A delivery may use at most 256 project variables.".into(),
        ));
    }
    let mut values = BTreeMap::new();
    let mut revisions = BTreeMap::new();
    let mut bytes = 0usize;
    for row in rows {
        let name: String = row.get("name");
        if !delivery_name_allowed(&name) {
            return Err(AppError::Invalid(
                "A project variable conflicts with the delivery runtime.".into(),
            ));
        }
        if row.get::<String, _>("kind") != "variable" {
            return Err(AppError::Unavailable(
                "Studio cannot give secrets to this delivery. Ask an administrator to set up the credential broker.".into(),
            ));
        }
        let value: String = row.get::<Option<String>, _>("value").ok_or_else(|| {
            AppError::Invalid(
                "A project variable has no value. Set a value or remove the variable.".into(),
            )
        })?;
        bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        if bytes > 1024 * 1024 {
            return Err(AppError::Invalid(
                "Delivery project variables exceed 1 MiB.".into(),
            ));
        }
        revisions.insert(
            name.clone(),
            json!({"id":row.get::<Uuid,_>("id"),"revision":row.get::<i64,_>("revision")}),
        );
        values.insert(name, value);
    }
    Ok(json!({"schemaVersion":1,"environment":environment,"values":values,"revisions":revisions}))
}

/// Freeze one consumer's effective values after applying environment overrides.
pub(crate) async fn binding_snapshot(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: &str,
    consumer: &str,
) -> AppResult<Value> {
    if !["build", "publication", "deployment"].contains(&consumer)
        || environment.len() > 128
        || !environment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_ .".contains(&b))
        || environment.contains(' ')
    {
        return Err(AppError::Invalid(
            "Invalid release environment or consumer.".into(),
        ));
    }
    let rows=sqlx::query("WITH effective AS (SELECT DISTINCT ON (name) id,name,kind,value,consumers,revision FROM project_variables WHERE project_id=$1 AND environment IN ('',$2) ORDER BY name,(environment=$2) DESC) SELECT id,name,kind,value,revision FROM effective WHERE $3=ANY(consumers) ORDER BY name LIMIT 321")
        .bind(project).bind(environment).bind(consumer).fetch_all(conn).await?;
    let mut variables = BTreeMap::new();
    let mut secrets = BTreeMap::new();
    for row in rows {
        let name: String = row.get("name");
        if row.get::<String, _>("kind") == "secret" {
            secrets.insert(
                name,
                json!({"id":row.get::<Uuid,_>("id"),"revision":row.get::<i64,_>("revision")}),
            );
        } else {
            variables.insert(
                name,
                row.get::<Option<String>, _>("value")
                    .ok_or_else(|| AppError::Invalid("Release variable has no value.".into()))?,
            );
        }
    }
    if variables.len() > 256
        || secrets.len() > 64
        || serde_json::to_vec(&variables)
            .map_err(|e| AppError::Internal(e.into()))?
            .len()
            > 32 * 1024
    {
        return Err(AppError::Invalid(
            "Release bindings exceed their size limit.".into(),
        ));
    }
    Ok(json!({"variables":variables,"secrets":secrets}))
}
pub(crate) async fn build_snapshot(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: &str,
) -> AppResult<BTreeMap<String, String>> {
    serde_json::from_value(
        binding_snapshot(conn, project, environment, "build").await?["variables"].clone(),
    )
    .map_err(|e| AppError::Internal(e.into()))
}
pub(crate) async fn build_secrets_snapshot(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: &str,
) -> AppResult<Value> {
    Ok(binding_snapshot(conn, project, environment, "build").await?["secrets"].clone())
}
