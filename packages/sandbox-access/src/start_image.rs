//! Which image a project-template sandbox starts from, and why.
//!
//! Access decides at `CreateSandbox` admission whether a project's `snap-`
//! template serves Studio's recorded snapshot ([`Config::placement_with`]). The
//! owner cannot see that decision in OpenShell's response, so access returns
//! it in the [`HEADER`] response header of the `CreateSandbox` it admitted.
//! The template is converged under the store mutation lock that admission
//! holds until the upstream answers, so the decision names the image the new
//! sandbox was created from.
use crate::config::{Config, ProjectPlacement, is_project_template};
use crate::project_snapshot::{StudioSnapshot, digest, snapshot_repository};
use serde::{Deserialize, Serialize};

/// The `CreateSandbox` response header that carries the [`StartImage`] as JSON.
pub const HEADER: &str = "x-system-start-image";

/// Where a project-template sandbox's image came from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "source", rename_all = "kebab-case", deny_unknown_fields)]
pub enum StartImage {
    /// Studio's recorded project snapshot, verified by access.
    Snapshot { image: String },
    /// An operator-configured project placement, which takes precedence.
    Operator { image: String },
    /// The plain thread-minion image.
    ThreadImage { image: String, reason: Fallback },
}

/// Why a project-template sandbox started on the plain thread image.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fallback {
    /// Studio has no ready snapshot for the project on this runtime.
    NoSnapshot,
    /// The recorded snapshot was built on an earlier thread image.
    StaleBase,
    /// Refused: the record names another project.
    OtherProject,
    /// Refused: this runtime has no snapshot repository to serve from.
    NoSnapshotRepository,
    /// Refused: the recorded image is not pinned by digest.
    NotDigestPinned,
    /// Refused: the recorded image is outside the project's snapshot repository.
    OutsideRepository,
    /// Refused: the recorded base image is not pinned by digest.
    BaseNotPinned,
    /// Refused: this runtime's thread image is not pinned by digest.
    ThreadImageNotPinned,
    /// Refused by a check this list does not name.
    Unverified,
}

/// The start image of a sandbox created from `template`, or `None` for a
/// template that is not a project template (or has no placement at all).
/// `snapshot` must be what Studio returned for this exact runtime.
pub fn decide(
    config: &Config,
    template: &str,
    tenant_id: &str,
    snapshot: Option<&StudioSnapshot>,
) -> Option<StartImage> {
    if !is_project_template(template) {
        return None;
    }
    let placement = config.placement_with(template, tenant_id, snapshot)?;
    let image = placement.image.to_owned();
    if config
        .placements()
        .any(|placed| placed.template == template)
    {
        return Some(StartImage::Operator { image });
    }
    let reason = match snapshot {
        None => Fallback::NoSnapshot,
        Some(snapshot) if snapshot.image == image => return Some(StartImage::Snapshot { image }),
        Some(snapshot) => fallback(config, template, tenant_id, snapshot),
    };
    Some(StartImage::ThreadImage { image, reason })
}

/// Why access did not serve `snapshot`, checked in the order a reader would
/// fix them. Mirrors [`Config::accepts_snapshot`].
fn fallback(
    config: &Config,
    template: &str,
    tenant_id: &str,
    snapshot: &StudioSnapshot,
) -> Fallback {
    if template != ProjectPlacement::template_for(snapshot.project) {
        return Fallback::OtherProject;
    }
    let Some(prefix) = config.snapshot_prefix() else {
        return Fallback::NoSnapshotRepository;
    };
    if crate::config::validate_image(&snapshot.image, false).is_err() {
        return Fallback::NotDigestPinned;
    }
    let expected = snapshot_repository(&prefix, tenant_id, snapshot.project);
    if snapshot
        .image
        .rsplit_once("@sha256:")
        .is_none_or(|(repository, _)| repository != expected)
    {
        return Fallback::OutsideRepository;
    }
    let Some(base) = digest(&snapshot.base_image) else {
        return Fallback::BaseNotPinned;
    };
    match config.thread_image().and_then(digest) {
        None => Fallback::ThreadImageNotPinned,
        Some(thread) if thread != base => Fallback::StaleBase,
        // `accepts_snapshot` refused a record these checks pass; report the
        // refusal without inventing a cause.
        Some(_) => Fallback::Unverified,
    }
}

impl StartImage {
    /// The header value: compact JSON, which is always visible ASCII here
    /// because every field is a validated image reference or a fixed name.
    pub fn header_value(&self) -> Option<axum::http::HeaderValue> {
        serde_json::to_string(self)
            .ok()
            .and_then(|json| axum::http::HeaderValue::from_str(&json).ok())
    }
}

#[cfg(test)]
#[path = "start_image_tests.rs"]
mod tests;
