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
        return Err(AppError::Invalid("Invalid delivery environment.".into()));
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
                "Delivery secrets require an authorized credential broker.".into(),
            ));
        }
        let value: String = row
            .get::<Option<String>, _>("value")
            .ok_or_else(|| AppError::Invalid("Project variable has no value.".into()))?;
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

/// Resolve plain values bound to a build, after environment overrides.
pub(crate) async fn build_snapshot(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: &str,
) -> AppResult<BTreeMap<String, String>> {
    if environment.len() > 128
        || !environment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(AppError::Invalid("Invalid build environment.".into()));
    }
    let rows = sqlx::query("WITH effective AS (SELECT DISTINCT ON (name) name,kind,value,consumers FROM project_variables WHERE project_id=$1 AND environment IN ('',$2) ORDER BY name,(environment=$2) DESC) SELECT name,kind,value FROM effective WHERE 'build'=ANY(consumers) ORDER BY name LIMIT 257")
        .bind(project).bind(environment).fetch_all(conn).await?;
    if rows.len() > 256 {
        return Err(AppError::Invalid(
            "A build may use at most 256 project variables.".into(),
        ));
    }
    let mut values = BTreeMap::new();
    for row in rows {
        if row.get::<String, _>("kind") != "variable" {
            continue;
        }
        values.insert(
            row.get::<String, _>("name"),
            row.get::<Option<String>, _>("value")
                .ok_or_else(|| AppError::Invalid("Build variable has no value.".into()))?,
        );
    }
    if serde_json::to_vec(&values)
        .map_err(|e| AppError::Internal(e.into()))?
        .len()
        > 32 * 1024
    {
        return Err(AppError::Invalid("Build variables exceed 32 KiB.".into()));
    }
    Ok(values)
}

/// Capture secret identity and version, never its storage reference or bytes.
pub(crate) async fn build_secrets_snapshot(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: &str,
) -> AppResult<Value> {
    let rows = sqlx::query("WITH effective AS (SELECT DISTINCT ON (name) id,name,kind,consumers,revision FROM project_variables WHERE project_id=$1 AND environment IN ('',$2) ORDER BY name,(environment=$2) DESC) SELECT id,name,revision FROM effective WHERE kind='secret' AND 'build'=ANY(consumers) ORDER BY name LIMIT 65")
        .bind(project).bind(environment).fetch_all(conn).await?;
    if rows.len() > 64 {
        return Err(AppError::Invalid(
            "A build may use at most 64 secrets.".into(),
        ));
    }
    let values: BTreeMap<String, Value> = rows
        .into_iter()
        .map(|row| {
            (
                row.get("name"),
                json!({"id":row.get::<Uuid,_>("id"),"revision":row.get::<i64,_>("revision")}),
            )
        })
        .collect();
    Ok(json!(values))
}
