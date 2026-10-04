//! Packaged deployment resources; independent of the source checkout at runtime.
use anyhow::Result;
include!(concat!(env!("OUT_DIR"), "/chart_resources.rs"));
pub fn repository_root() -> &'static std::path::Path {
    std::path::Path::new(env!("SYSTEM_REPOSITORY_ROOT"))
}
pub fn chart() -> Result<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    for (name, bytes) in CHART_FILES {
        let path = directory.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    Ok(directory)
}

pub fn examples() -> Result<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    for (name, bytes) in EXAMPLE_FILES {
        let path = directory.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    Ok(directory)
}
pub fn export(output: &std::path::Path) -> Result<()> {
    anyhow::ensure!(!output.exists(), "resource output already exists");
    std::fs::create_dir_all(output)?;
    std::fs::write(
        output.join("compose.template.json"),
        include_bytes!(concat!(env!("OUT_DIR"), "/compose.template.json")),
    )?;
    std::fs::write(
        output.join("host-docker.template.json"),
        include_bytes!(concat!(env!("OUT_DIR"), "/host-docker.template.json")),
    )?;
    std::fs::write(
        output.join("studio-candidate.compose.json"),
        include_bytes!(concat!(env!("OUT_DIR"), "/studio-candidate.compose.json")),
    )?;
    for (name, bytes) in CHART_FILES {
        let path = output.join("helm/system").join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    for (name, bytes) in EXAMPLE_FILES {
        let path = output.join("examples/local-projects").join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    for (name, bytes) in ADDITIONAL_FILES {
        let path = output.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
        #[cfg(unix)]
        if name.ends_with(".sh") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}
