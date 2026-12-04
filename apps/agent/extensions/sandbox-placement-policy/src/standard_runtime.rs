//! Fixed filesystem authority for normal, non-Docker tool sandboxes.
//! Paths follow OpenShell's restrictive defaults; only /sandbox is added for work.
use crate::{FilesystemPolicy, LandlockPolicy, ProcessPolicy};

pub fn filesystem() -> FilesystemPolicy {
    FilesystemPolicy {
        include_workdir: false,
        read_only: [
            "/bin",
            "/dev/urandom",
            "/etc",
            "/lib",
            "/proc",
            "/usr",
            "/var/log",
        ]
        .map(str::to_owned)
        .into(),
        read_write: ["/dev/null", "/sandbox", "/tmp"].map(str::to_owned).into(),
    }
}

pub fn landlock() -> LandlockPolicy {
    LandlockPolicy {
        compatibility: "hard_requirement".into(),
    }
}

/// Kubernetes hydrates this identity; Podman retains the image's OCI user.
pub fn valid_observed_process(process: Option<&ProcessPolicy>) -> bool {
    process.is_none_or(|p| p.run_as_user == "sandbox" && p.run_as_group == "sandbox")
}
