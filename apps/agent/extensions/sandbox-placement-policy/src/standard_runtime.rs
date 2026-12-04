//! Fixed filesystem authority for normal, non-Docker tool sandboxes.
//! Paths follow OpenShell's restrictive defaults; /sandbox is added for work and
//! /var/lib/system-agent holds the owner-delivered agent bundle (locked read-only
//! for launched workloads by agent-launcher.c's nested Landlock ruleset).
use crate::{FilesystemPolicy, LandlockPolicy, ProcessPolicy};

const READ_ONLY: [&str; 7] = [
    "/bin",
    "/dev/urandom",
    "/etc",
    "/lib",
    "/proc",
    "/usr",
    "/var/log",
];

pub fn filesystem() -> FilesystemPolicy {
    FilesystemPolicy {
        include_workdir: false,
        read_only: READ_ONLY.map(str::to_owned).into(),
        read_write: ["/dev/null", "/sandbox", "/tmp", "/var/lib/system-agent"]
            .map(str::to_owned)
            .into(),
    }
}

/// Previous canonical filesystem policy (without `/var/lib/system-agent`), accepted
/// during rolling upgrades between `apps/agent` and `packages/sandbox-access`.
pub fn legacy_filesystem() -> FilesystemPolicy {
    FilesystemPolicy {
        include_workdir: false,
        read_only: READ_ONLY.map(str::to_owned).into(),
        read_write: ["/dev/null", "/sandbox", "/tmp"].map(str::to_owned).into(),
    }
}

pub fn valid_filesystem(policy: &FilesystemPolicy) -> bool {
    *policy == filesystem() || *policy == legacy_filesystem()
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
