//! OS-owner enrollment of the single local workspace; no HTTP enrollment authority.
use crate::{
    App,
    config::{Config, DeploymentProfile},
    provision,
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
};

/// Non-secret enrollment output. The credential remains in the existing private store.
#[derive(Debug, Serialize)]
pub struct EnrollmentReceipt {
    pub tenant_id: String,
    pub workspace_id: String,
    pub team_namespace: String,
    pub sandbox_namespace: String,
    pub tenant_principal: String,
    pub credential_file: PathBuf,
    pub workload_template: String,
    pub workload_template_version: String,
    pub sandbox_image: String,
}
/// Non-secret confirmation that local enrollment is no longer published.
#[derive(Debug, Serialize)]
pub struct RemovalReceipt {
    pub tenant_id: String,
    pub workspace_id: String,
    pub enrolled: bool,
}

/// Validate local ownership before initializing the ordinary Access service.
pub fn load_owned_config(path: &Path) -> Result<Config> {
    let uid = rustix::process::geteuid().as_raw();
    owned_file(path, true, uid)?;
    let config = Config::load(path)?;
    ensure!(
        config.deployment_profile == DeploymentProfile::StandaloneLocal,
        "owner enrollment requires standalone-local profile"
    );
    for key in [&config.signing_key_file, &config.admin_client_key_file] {
        owned_file(key, true, uid)?;
    }
    for public in [
        &config.jwks_file,
        &config.private_ca_file,
        &config.admin_client_cert_file,
    ] {
        owned_file(public, false, uid)?;
    }
    ensure_state(&config.state_dir, uid)?;
    Ok(config)
}
/// Reuse production workspace, template, membership, credential and mTLS enrollment.
pub async fn enroll_local(config_file: &Path, foundry_ca: &Path) -> Result<EnrollmentReceipt> {
    let config = load_owned_config(config_file)?;
    let uid = rustix::process::geteuid().as_raw();
    owned_file(foundry_ca, false, uid)?;
    let mut certificate = String::new();
    File::open(foundry_ca)?
        .take(65537)
        .read_to_string(&mut certificate)?;
    ensure!(
        certificate.len() <= 65536 && !certificate.contains("PRIVATE KEY"),
        "public Studio authorization certificate required"
    );
    reqwest::Certificate::from_pem(certificate.as_bytes())?;
    let _lock = operator_lock(&config.state_dir, uid)?;
    let app = App::from_config(config)?;
    let outcome = provision::enroll_workspace(
        &app,
        "local",
        provision::Enrollment {
            foundry_ca_pem: Some(certificate),
            ..Default::default()
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("local enrollment rejected: {}", e.1))?;
    Ok(enrollment_receipt(&app, outcome))
}
pub(crate) fn enrollment_receipt(
    app: &App,
    outcome: provision::EnrollmentOutcome,
) -> EnrollmentReceipt {
    let b = outcome.binding;
    EnrollmentReceipt {
        tenant_id: b.tenant_id,
        workspace_id: b.workspace_id,
        team_namespace: b.team_namespace,
        sandbox_namespace: b.sandbox_namespace,
        tenant_principal: b.tenant_principal,
        credential_file: app.store.credential_path("local"),
        workload_template: crate::templates::NAME.into(),
        workload_template_version: outcome.template_version,
        sandbox_image: app.config.sandbox_image.clone(),
    }
}
/// Revoke only an empty owned local workspace through production cleanup checks.
pub async fn remove_local(config_file: &Path) -> Result<RemovalReceipt> {
    let config = load_owned_config(config_file)?;
    let _lock = operator_lock(&config.state_dir, rustix::process::geteuid().as_raw())?;
    let app = App::from_config(config)?;
    provision::remove_workspace(&app, "local")
        .await
        .map_err(|e| anyhow::anyhow!("local removal rejected: {}", e.1))?;
    ensure!(
        app.store.binding("local")?.is_none(),
        "local enrollment survived removal"
    );
    Ok(RemovalReceipt {
        tenant_id: "local".into(),
        workspace_id: "local".into(),
        enrolled: false,
    })
}
fn safe_path(path: &Path, uid: u32) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
        "operator path must be absolute without traversal"
    );
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(m) => {
                ensure!(
                    !m.file_type().is_symlink(),
                    "operator paths cannot traverse symlinks"
                );
                if ancestor != path {
                    ensure!(
                        m.is_dir()
                            && (m.uid() == uid || m.uid() == 0)
                            && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0),
                        "untrusted operator path parent"
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn owned_file(path: &Path, private: bool, uid: u32) -> Result<()> {
    safe_path(path, uid)?;
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file()
            && m.uid() == uid
            && m.nlink() == 1
            && m.len() <= 1024 * 1024
            && m.mode() & if private { 0o077 } else { 0o022 } == 0,
        "operator file ownership or permissions are unsafe"
    );
    Ok(())
}
fn ensure_state(path: &Path, uid: u32) -> Result<()> {
    safe_path(path, uid)?;
    if !path.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    safe_path(path, uid)?;
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0,
        "operator state must be private and owned by the current OS user"
    );
    let mut pending = vec![path.to_path_buf()];
    let mut count = 0usize;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            count += 1;
            ensure!(count <= 4096, "local state inventory exceeds bound");
            let path = entry?.path();
            let m = fs::symlink_metadata(&path)?;
            ensure!(
                m.uid() == uid && !m.file_type().is_symlink(),
                "foreign or symlinked local state"
            );
            if m.is_dir() {
                ensure!(m.mode() & 0o022 == 0, "writable local state directory");
                pending.push(path);
            } else {
                owned_file(&path, true, uid)?;
            }
        }
    }
    Ok(())
}
struct OperatorLock(File);
impl Drop for OperatorLock {
    fn drop(&mut self) {
        if self.0.unlock().is_err() {
            tracing::warn!("local operator lock release failed");
        }
    }
}
fn operator_lock(root: &Path, uid: u32) -> Result<OperatorLock> {
    let path = root.join("operator.lock");
    safe_path(&path, uid)?;
    let fd = rustix::fs::open(
        &path,
        rustix::fs::OFlags::RDWR
            | rustix::fs::OFlags::CREATE
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NOFOLLOW,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )?;
    let file = File::from(fd);
    owned_file(&path, true, uid)?;
    file.try_lock()
        .context("another local operator command is running")?;
    Ok(OperatorLock(file))
}
#[cfg(test)]
#[path = "local_operator_owner_tests.rs"]
mod owner_tests;
