//! Operator-owned publication authority. Models cannot select or write this file.
use super::{Request, valid_image};
use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const AUTHORITY: &str = "/run/system/publication-projects.json";
const MAX_BYTES: usize = 65536;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    schema_version: u32,
    projects: Vec<Project>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    scope: String,
    project_id: String,
    project_slug: String,
    component: Option<String>,
    builder_image: String,
    runtime_image: String,
}
fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
pub(super) fn parse(bytes: &[u8]) -> Result<Registration> {
    ensure!(
        bytes.len() <= MAX_BYTES,
        "publication authority exceeds size limit"
    );
    let registration: Registration =
        serde_json::from_slice(bytes).map_err(|_| anyhow!("invalid publication authority"))?;
    ensure!(
        registration.schema_version == 1
            && !registration.projects.is_empty()
            && registration.projects.len() <= 128,
        "invalid publication authority"
    );
    let mut ids = HashSet::new();
    let mut slugs = HashSet::new();
    for project in &registration.projects {
        ensure!(
            matches!(project.scope.as_str(), "local" | "foundry")
                && uuid::Uuid::parse_str(&project.project_id)
                    .is_ok_and(|id| !id.is_nil() && id.to_string() == project.project_id)
                && name(&project.project_slug)
                && project.component.as_deref().is_none_or(name)
                && valid_image(&project.builder_image)
                && valid_image(&project.runtime_image)
                && ids.insert((&project.scope, &project.project_id))
                && slugs.insert((&project.scope, &project.project_slug)),
            "invalid publication authority"
        );
    }
    Ok(registration)
}
impl Registration {
    pub(super) fn authorize(&self, request: &Request) -> Result<()> {
        ensure!(
            self.projects.iter().any(|p| p.scope == request.scope
                && p.project_id == request.project_id
                && p.project_slug == request.project_slug
                && p.component == request.component
                && p.builder_image == request.builder_image
                && p.runtime_image == request.runtime_image),
            "publication project or image policy is not registered"
        );
        Ok(())
    }
}
pub(super) fn authorize(request: &Request) -> Result<()> {
    let path = Path::new(AUTHORITY);
    // Ancestor ownership prevents replacing the protected file through a writable
    // directory. The file itself must also be mounted read-only in the worker.
    for directory in [Path::new("/"), Path::new("/run"), Path::new("/run/system")] {
        let metadata = std::fs::symlink_metadata(directory)
            .map_err(|_| anyhow!("publication authority unavailable"))?;
        ensure!(
            metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "publication authority directory is not protected"
        );
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| anyhow!("publication authority unavailable"))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == 0
            && metadata.mode() & 0o222 == 0
            && metadata.len() <= MAX_BYTES as u64,
        "publication authority is not protected"
    );
    readonly_mount(&file)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    parse(&bytes)?.authorize(request)
}
#[cfg(target_os = "linux")]
fn readonly_mount(file: &std::fs::File) -> Result<()> {
    use std::os::fd::AsRawFd;
    let mut status = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // fstatvfs observes the already-open file's mount, including an individual
    // read-only bind mount, without a path replacement race.
    let result = unsafe { libc::fstatvfs(file.as_raw_fd(), status.as_mut_ptr()) };
    ensure!(result == 0, "publication authority mount unavailable");
    let status = unsafe { status.assume_init() };
    ensure!(
        status.f_flag & libc::ST_RDONLY != 0,
        "publication authority requires a read-only mount"
    );
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn readonly_mount(_: &std::fs::File) -> Result<()> {
    Err(anyhow!(
        "registered publication requires a Linux read-only authority mount"
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_publish::tests::request;
    use serde_json::json;

    fn authority(request: &super::super::Request) -> serde_json::Value {
        json!({"schema_version":1,"projects":[{"scope":request.scope,
            "project_id":request.project_id,"project_slug":request.project_slug,
            "component":request.component,"builder_image":request.builder_image,
            "runtime_image":request.runtime_image}]})
    }
    #[test]
    fn writable_or_unsupported_mount_is_not_authority() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(readonly_mount(file.as_file()).is_err());
    }
    #[test]
    #[ignore = "requires an operator-provisioned Linux read-only authority mount"]
    fn provisioned_linux_authority_matches_only_its_tuple() {
        // The repository gate includes every ignored test. This fixture also needs
        // an explicit operator mount, so only its dedicated Linux gate opts in.
        if std::env::var_os("SYSTEM_TEST_PUBLICATION_AUTHORITY").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        {
            eprintln!(
                "Linux publication authority fixture not provisioned; run with SYSTEM_TEST_PUBLICATION_AUTHORITY=1 on the protected read-only mount."
            );
            return;
        }
        let policy = parse(&std::fs::read(AUTHORITY).unwrap()).unwrap();
        let project = &policy.projects[0];
        let selected = super::super::Request {
            scope: project.scope.clone(),
            project_id: project.project_id.clone(),
            project_slug: project.project_slug.clone(),
            component: project.component.clone(),
            builder_image: project.builder_image.clone(),
            runtime_image: project.runtime_image.clone(),
            ..request()
        };
        authorize(&selected).unwrap();
        let foreign = super::super::Request {
            project_id: uuid::Uuid::new_v4().to_string(),
            ..selected
        };
        assert!(authorize(&foreign).is_err());
    }
    #[test]
    fn registration_binds_every_operator_owned_input() {
        let registered = super::super::Request {
            project_id: uuid::Uuid::new_v4().to_string(),
            project_slug: "ordinary-project".into(),
            ..request()
        };
        let policy = parse(&serde_json::to_vec(&authority(&registered)).unwrap()).unwrap();
        policy.authorize(&registered).unwrap();
        for field in [
            "scope",
            "project_id",
            "project_slug",
            "component",
            "builder_image",
            "runtime_image",
        ] {
            let mut changed = serde_json::to_value(&registered).unwrap();
            changed[field] = json!("foreign");
            let changed = serde_json::from_value(changed).unwrap();
            assert!(
                policy.authorize(&changed).is_err(),
                "accepted changed {field}"
            );
        }
        assert!(parse(br#"{"schema_version":1,"projects":[]}"#).is_err());
    }
    #[test]
    fn invalid_or_ambiguous_authority_is_rejected() {
        let registered = request();
        let valid = authority(&registered);
        for (field, value) in [
            ("project_id", json!("../escape")),
            ("project_slug", json!("../escape")),
            ("scope", json!("cloud")),
            ("builder_image", json!("rust:latest")),
            ("runtime_image", json!("debian:latest")),
            ("component", json!("../escape")),
        ] {
            let mut changed = valid.clone();
            changed["projects"][0][field] = value;
            assert!(parse(&serde_json::to_vec(&changed).unwrap()).is_err());
        }
        let mut duplicate = valid.clone();
        duplicate["projects"]
            .as_array_mut()
            .unwrap()
            .push(valid["projects"][0].clone());
        assert!(parse(&serde_json::to_vec(&duplicate).unwrap()).is_err());
        let mut unknown = valid;
        unknown["authority_file"] = json!("/model-selected");
        assert!(parse(&serde_json::to_vec(&unknown).unwrap()).is_err());
        assert!(parse(&vec![b' '; 65537]).is_err());
    }
}
