//! Studio-recorded project snapshots, served only after access verifies them.
//!
//! Studio owns which snapshot a project has, but it is trusted for tenant
//! authorization, not for images. Access serves a recorded image under the
//! project's `snap-` template only when it is pinned by digest, lives in exactly
//! `<snapshot prefix>/<tenant id>/<project UUID>` (the prefix is the sibling
//! `snapshots` repository of the thread-minion image's repository, or an
//! operator override), and was built on that runtime's current thread-minion
//! image. Otherwise the template is the thread-minion placement, exactly as for
//! a project without a snapshot.
use crate::config::{Config, Placement, ProjectPlacement, THREAD_TEMPLATE, is_project_template};
use anyhow::{Context, ensure};
use serde::Deserialize;
use uuid::Uuid;

/// The longest image reference access accepts from Studio.
const MAX_REFERENCE: usize = 512;

/// The current ready snapshot Studio returns for a thread placement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StudioSnapshot {
    /// The thread's project the snapshot belongs to. It must match the
    /// placement's `snap-` template and the image repository.
    pub project: Uuid,
    /// `<repository>@sha256:<64 hex>`.
    pub image: String,
    /// The thread-minion image the snapshot was built on.
    pub base_image: String,
}

/// The `snapshot` member of an authorization response. Absent or `null` means
/// the project has no ready snapshot for the runtime. Any other shape is a
/// broken response, which fails the authorization (closed) rather than
/// silently placing the thread from another image.
pub(crate) fn from_authorization(
    result: &serde_json::Value,
) -> anyhow::Result<Option<StudioSnapshot>> {
    let Some(value) = result.get("snapshot").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let snapshot: StudioSnapshot =
        serde_json::from_value(value.clone()).context("invalid snapshot record")?;
    ensure!(
        [&snapshot.image, &snapshot.base_image]
            .iter()
            .all(|reference| !reference.is_empty() && reference.len() <= MAX_REFERENCE),
        "invalid snapshot record"
    );
    Ok(Some(snapshot))
}

/// An operator snapshot repository prefix: `<host>[:port]/<path>` without a
/// scheme, tag, digest or trailing slash.
pub(crate) fn validate_registry(registry: &str) -> anyhow::Result<()> {
    ensure!(
        !registry.is_empty()
            && registry.len() <= 255
            && !registry.contains("://")
            && !registry.contains('@')
            && !registry.starts_with('/')
            && !registry.ends_with('/')
            && !registry.contains("//")
            && registry
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._:/-".contains(&b)),
        "snapshot_registry must be a repository prefix such as registry.example/team/snapshots"
    );
    Ok(())
}

/// The 64 lowercase hex digits of a `sha256:<hex>` image ID or a
/// `<repository>@sha256:<hex>` reference.
fn digest(reference: &str) -> Option<&str> {
    let hex = match reference.rsplit_once("@sha256:") {
        Some((repository, hex)) if !repository.is_empty() => hex,
        Some(_) => return None,
        None => reference.strip_prefix("sha256:")?,
    };
    (hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(hex)
}

/// The trusted snapshot repository of a runtime: the sibling of its
/// thread-minion image's parent repository, named `snapshots`. Artifact Registry
/// permissions are per repository, so recorded snapshots never share one with
/// release images: `host/p1/dashboard/thread-minion@sha256:…` trusts
/// `host/p1/snapshots`. The derived prefix must stay in the operator's own
/// namespace below the host: `host/org/thread-minion` would derive
/// `host/snapshots`, which on GHCR or Docker Hub is another owner's namespace,
/// so it, a single-segment name, a name without a host and a local image ID
/// derive none. Such a runtime serves recorded snapshots only from an explicit
/// `snapshot_registry`.
pub fn derived_registry(thread_image: &str) -> Option<String> {
    let (repository, _) = thread_image.rsplit_once("@sha256:")?;
    let (parent, name) = repository.rsplit_once('/')?;
    let (grandparent, _) = parent.rsplit_once('/')?;
    let (host, namespace) = grandparent.split_once('/')?;
    if name.is_empty() || host.is_empty() || namespace.is_empty() || namespace.ends_with('/') {
        return None;
    }
    Some(format!("{grandparent}/snapshots"))
}

/// The one repository a tenant's project snapshot may live in:
/// `<prefix>/<tenant id>/<project UUID, hyphenated lowercase>`.
pub fn snapshot_repository(prefix: &str, tenant_id: &str, project: Uuid) -> String {
    format!("{prefix}/{tenant_id}/{}", project.hyphenated())
}

impl Config {
    fn thread_image(&self) -> Option<&str> {
        self.owner_placements
            .iter()
            .find(|placement| placement.template == THREAD_TEMPLATE)
            .map(|placement| placement.image.as_str())
    }

    /// The repository prefix this runtime serves recorded snapshots from: the
    /// optional operator `snapshot_registry`, else [`derived_registry`].
    pub fn snapshot_prefix(&self) -> Option<String> {
        self.snapshot_registry
            .clone()
            .or_else(|| self.thread_image().and_then(derived_registry))
    }

    /// Whether this runtime profile may serve `snapshot` to `tenant_id`: a
    /// digest-pinned image whose repository is exactly
    /// [`snapshot_repository`] for the tenant and the record's project, built on
    /// its current thread-minion image.
    pub fn accepts_snapshot(&self, tenant_id: &str, snapshot: &StudioSnapshot) -> bool {
        let (Some(prefix), Some(thread)) = (self.snapshot_prefix(), self.thread_image()) else {
            return false;
        };
        let expected = snapshot_repository(&prefix, tenant_id, snapshot.project);
        let bound = snapshot
            .image
            .rsplit_once("@sha256:")
            .is_some_and(|(repository, _)| repository == expected);
        crate::config::validate_image(&snapshot.image, false).is_ok()
            && bound
            && digest(&snapshot.base_image).is_some()
            && digest(&snapshot.base_image) == digest(thread)
    }

    /// The placement the owner creates from `template`, given Studio's record for
    /// the thread's project. Operator configuration wins; then an accepted record,
    /// with the thread-minion resources; otherwise the configured placement or the
    /// thread-minion fallback of [`Config::placement`].
    pub fn placement_with<'a>(
        &'a self,
        template: &'a str,
        tenant_id: &str,
        snapshot: Option<&'a StudioSnapshot>,
    ) -> Option<Placement<'a>> {
        let configured = self
            .placements()
            .any(|placement| placement.template == template);
        match snapshot {
            Some(snapshot)
                if !configured
                    && is_project_template(template)
                    && template == ProjectPlacement::template_for(snapshot.project)
                    && self.accepts_snapshot(tenant_id, snapshot) =>
            {
                self.placement(THREAD_TEMPLATE).map(|thread| Placement {
                    template,
                    image: &snapshot.image,
                    resources: thread.resources,
                })
            }
            _ => self.placement(template),
        }
    }
}

#[cfg(test)]
#[path = "project_snapshot_tests.rs"]
mod tests;
