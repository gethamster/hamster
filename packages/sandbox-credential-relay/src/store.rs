//! Immutable reference files and durable, local-only revocation markers.
use crate::proto::openshell::{
    credentials::v1::{DeleteCredentialRequest, ResolveCredentialRequest, StoreCredentialRequest},
    datamodel::v1::CredentialHandle,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tonic::Status;

pub const DRIVER: &str = "sandbox-credential-relay";
#[derive(Clone)]
pub struct Store {
    root: Arc<PathBuf>,
    lock: Arc<Mutex<()>>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    version: u8,
    pub workspace: String,
    pub provider: String,
    provider_id: String,
    pub key: String,
    object_id: String,
}
impl Reference {
    fn new(
        workspace: &str,
        provider: &str,
        provider_id: &str,
        key: &str,
        object_id: &str,
    ) -> Result<Self, Status> {
        if workspace.is_empty()
            || workspace.len() > 63
            || !workspace
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || workspace.starts_with('-')
            || workspace.ends_with('-')
        {
            return Err(Status::invalid_argument("canonical workspace required"));
        }
        if provider.is_empty()
            || provider.len() > 253
            || !provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Status::invalid_argument("canonical provider name required"));
        }
        if key.is_empty()
            || key.len() > 256
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || key.as_bytes()[0].is_ascii_digit()
        {
            return Err(Status::invalid_argument("runtime environment key required"));
        }
        for id in [provider_id, object_id] {
            if uuid::Uuid::parse_str(id).is_err() {
                return Err(Status::invalid_argument("gateway object UUID required"));
            }
        }
        Ok(Self {
            version: 1,
            workspace: workspace.into(),
            provider: provider.into(),
            provider_id: provider_id.into(),
            key: key.into(),
            object_id: object_id.into(),
        })
    }
    fn same_owner(&self, other: &Self) -> bool {
        self.workspace == other.workspace
            && self.provider == other.provider
            && self.provider_id == other.provider_id
            && self.key == other.key
    }
}
fn unavailable(_: impl std::fmt::Debug) -> Status {
    Status::unavailable("credential reference storage unavailable")
}
fn handle_id(handle: &CredentialHandle) -> Result<&str, Status> {
    if handle.driver != DRIVER {
        return Err(Status::permission_denied("foreign credential driver"));
    }
    handle
        .handle
        .strip_prefix("v1:")
        .filter(|id| {
            id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or_else(|| Status::invalid_argument("invalid credential reference"))
}
fn write_new(path: &Path, bytes: &[u8]) -> Result<bool, Status> {
    let temporary = path.with_file_name(format!(".pending-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(unavailable)?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(unavailable)?;
        match fs::hard_link(&temporary, path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(unavailable(error)),
        }
    })();
    let _ = fs::remove_file(&temporary);
    result
}

impl Store {
    pub fn open(root: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(root.is_absolute(), "reference directory must be absolute");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let metadata = fs::symlink_metadata(&root)?;
        anyhow::ensure!(
            metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "private reference directory required"
        );
        Ok(Self {
            root: Arc::new(root),
            lock: Arc::new(Mutex::new(())),
        })
    }
    fn read(&self, handle: &CredentialHandle) -> Result<Reference, Status> {
        self.read_file(handle, false)
    }
    fn read_file(
        &self,
        handle: &CredentialHandle,
        include_deleted: bool,
    ) -> Result<Reference, Status> {
        let id = handle_id(handle)?;
        let path = self.root.join(format!("{id}.json"));
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Status::not_found("credential reference not found")
            } else {
                unavailable(error)
            }
        })?;
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o077 != 0
            || metadata.len() > 4096
        {
            return Err(Status::failed_precondition(
                "invalid credential reference file",
            ));
        }
        if !include_deleted
            && self
                .root
                .join(format!("{id}.deleted"))
                .try_exists()
                .map_err(unavailable)?
        {
            return Err(Status::not_found("credential reference deleted"));
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(unavailable)?
            .take(4097)
            .read_to_end(&mut bytes)
            .map_err(unavailable)?;
        let reference: Reference = serde_json::from_slice(&bytes).map_err(unavailable)?;
        let expected = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&reference).map_err(unavailable)?)
        );
        if expected != id || reference.version != 1 {
            return Err(Status::failed_precondition(
                "credential reference identity differs",
            ));
        }
        Ok(reference)
    }
    pub fn put(&self, request: &StoreCredentialRequest) -> Result<CredentialHandle, Status> {
        if request.value != "openshell:shared-credential" {
            return Err(Status::invalid_argument(
                "shared credential reference marker required",
            ));
        }
        let object_id = if request.object_id.is_empty() {
            &request.provider_id
        } else {
            &request.object_id
        };
        let reference = Reference::new(
            &request.workspace,
            &request.provider,
            &request.provider_id,
            &request.credential_key,
            object_id,
        )?;
        let _guard = self.lock.lock().map_err(unavailable)?;
        if let Some(handle) = &request.existing_handle {
            if !self.read(handle)?.same_owner(&reference) {
                return Err(Status::permission_denied("credential owner changed"));
            }
            return Ok(handle.clone());
        }
        let bytes = serde_json::to_vec(&reference).map_err(unavailable)?;
        let id = format!("{:x}", Sha256::digest(&bytes));
        let handle = CredentialHandle {
            driver: DRIVER.into(),
            handle: format!("v1:{id}"),
            ..Default::default()
        };
        if self
            .root
            .join(format!("{id}.deleted"))
            .try_exists()
            .map_err(unavailable)?
        {
            return Err(Status::failed_precondition(
                "credential reference was revoked",
            ));
        }
        if write_new(&self.root.join(format!("{id}.json")), &bytes)? {
            fs::File::open(&*self.root)
                .and_then(|file| file.sync_all())
                .map_err(unavailable)?;
        }
        if self.read(&handle)? != reference {
            return Err(Status::permission_denied("credential reference changed"));
        }
        Ok(handle)
    }
    pub fn resolve(&self, request: &ResolveCredentialRequest) -> Result<Reference, Status> {
        let _guard = self.lock.lock().map_err(unavailable)?;
        let handle = request
            .handle
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("credential reference required"))?;
        let reference = self.read(handle)?;
        let owner = Reference::new(
            &request.workspace,
            &request.provider,
            &request.provider_id,
            &request.credential_key,
            &request.provider_id,
        )?;
        if !reference.same_owner(&owner) {
            return Err(Status::permission_denied(
                "credential reference owner differs",
            ));
        }
        Ok(reference)
    }
    pub fn delete(&self, request: &DeleteCredentialRequest) -> Result<(), Status> {
        let _guard = self.lock.lock().map_err(unavailable)?;
        let handle = request
            .handle
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("credential reference required"))?;
        let id = handle_id(handle)?;
        let reference = self.read_file(handle, true)?;
        let owner = Reference::new(
            &request.workspace,
            &request.provider,
            &request.provider_id,
            &request.credential_key,
            &request.provider_id,
        )?;
        if !reference.same_owner(&owner) {
            return Err(Status::permission_denied(
                "credential reference owner differs",
            ));
        }
        write_new(&self.root.join(format!("{id}.deleted")), b"")?;
        fs::File::open(&*self.root)
            .and_then(|file| file.sync_all())
            .map_err(unavailable)?;
        Ok(())
    }
}
