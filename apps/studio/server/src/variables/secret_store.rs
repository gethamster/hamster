//! Project secret bytes live in the installation's Secret Manager, not PostgreSQL.
use super::*;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

fn unavailable() -> AppError {
    AppError::Unavailable("Project credential storage is unavailable.".into())
}
fn configuration() -> AppResult<(PathBuf, String)> {
    let command = studio_core::env::var("STUDIO_PROJECT_SECRETS_GCLOUD")
        .map(PathBuf::from)
        .map_err(|_| unavailable())?;
    let project =
        studio_core::env::var("STUDIO_PROJECT_SECRETS_PROJECT").map_err(|_| unavailable())?;
    if !command.is_absolute()
        || project.is_empty()
        || project.len() > 128
        || !project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(unavailable());
    }
    Ok((command, project))
}
pub(crate) fn available() -> bool {
    configuration().is_ok()
}

async fn run(args: &[&str], input: Option<&str>) -> AppResult<Vec<u8>> {
    let (executable, project) = configuration()?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .args(["--project", &project, "--quiet"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| unavailable())?;
    let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
    let mut stdout = child.stdout.take().ok_or_else(unavailable)?.take(65_537);
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let write = async {
            if let Some(value) = input {
                stdin.write_all(value.as_bytes()).await?;
            }
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let read = async {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).await?;
            Ok::<_, std::io::Error>(bytes)
        };
        let (_, bytes) = tokio::try_join!(write, read)?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((status, bytes))
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    if !result.0.success() || result.1.len() > 65_536 {
        return Err(unavailable());
    }
    Ok(result.1)
}

/// Each replacement gets a fresh immutable resource; ambiguous creates can be
/// inspected by ID without overwriting any earlier credential version.
pub(crate) async fn store(project: Uuid, version: Uuid, value: &str) -> AppResult<String> {
    let name = format!("system-project-{project}-{version}");
    run(
        &[
            "secrets",
            "create",
            &name,
            "--replication-policy=automatic",
            "--data-file=-",
            "--format=none",
        ],
        Some(value),
    )
    .await?;
    Ok(name)
}
fn validate(project: Uuid, reference: &str) -> AppResult<()> {
    let suffix = reference
        .strip_prefix(&format!("system-project-{project}-"))
        .ok_or(AppError::Forbidden)?;
    Uuid::parse_str(suffix).map_err(|_| AppError::Forbidden)?;
    Ok(())
}
pub(crate) async fn read(project: Uuid, reference: &str) -> AppResult<String> {
    validate(project, reference)?;
    let bytes = run(
        &["secrets", "versions", "access", "1", "--secret", reference],
        None,
    )
    .await?;
    String::from_utf8(bytes).map_err(|_| unavailable())
}
pub(crate) async fn revoke(project: Uuid, reference: &str) -> AppResult<()> {
    validate(project, reference)?;
    run(
        &[
            "secrets",
            "versions",
            "disable",
            "1",
            "--secret",
            reference,
            "--format=none",
        ],
        None,
    )
    .await?;
    Ok(())
}
