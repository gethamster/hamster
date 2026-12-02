//! Owner images a local install loads into Docker on first use.
//!
//! A local install keeps the delivery thread image as a `docker save` archive and
//! does not load it at install time: loaded, it takes about 7.5 GB of Docker's disk,
//! which a person who only talks to Chief never needs. The first sandbox created
//! from that image loads it here, before the create is forwarded to the gateway, so
//! the gateway's Docker driver finds it. Later creates find it present and go on at
//! once. Hosted and Standalone deployments configure nothing here and are unchanged.
use crate::ApiError;
use axum::http::StatusCode;
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf, process::Stdio};

/// How to reach Docker, and the archive to load for each image that may be absent.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalImages {
    pub docker_cli: PathBuf,
    pub docker_socket: PathBuf,
    /// Image reference (as an owner placement names it) to its `docker save` archive.
    pub archives: BTreeMap<String, PathBuf>,
}

/// One load at a time: a second create of the same image waits and then finds it.
static LOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl LocalImages {
    fn docker(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.docker_cli);
        command
            .env(
                "DOCKER_HOST",
                format!("unix://{}", self.docker_socket.display()),
            )
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn present(&self, image: &str) -> bool {
        self.docker()
            .args(["image", "inspect", "--format", "{{.Id}}", image])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }

    /// Loads `image` from its archive when it is configured and not in Docker yet.
    pub async fn ensure(&self, image: &str) -> Result<(), ApiError> {
        let Some(archive) = self.archives.get(image) else {
            return Ok(());
        };
        let _loading = LOADING.lock().await;
        if self.present(image).await {
            return Ok(());
        }
        tracing::info!(
            image,
            "loading the sandbox image into Docker for its first sandbox"
        );
        let output = self
            .docker()
            .args(["load", "--quiet", "--input"])
            .arg(archive)
            .output()
            .await
            .map_err(|error| {
                tracing::error!(image, %error, "the sandbox image could not be loaded");
                unavailable()
            })?;
        if !output.status.success() {
            tracing::error!(
                image,
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "the sandbox image could not be loaded"
            );
            return Err(unavailable());
        }
        if !self.present(image).await {
            tracing::error!(image, "the loaded archive does not hold the sandbox image");
            return Err(unavailable());
        }
        Ok(())
    }
}

fn unavailable() -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "sandbox_image_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in `docker` that keeps loaded images as files in its own folder.
    fn fake_docker(dir: &std::path::Path) -> LocalImages {
        let cli = dir.join("docker");
        let script = format!(
            "#!/bin/sh\nset -eu\nstore={store}\ncase \"$1\" in\n\
             image) [ -f \"$store/$(echo \"$5\" | tr : _)\" ] ;;\n\
             load) echo load >> \"$store/loads\"; touch \"$store/$(cat \"$4\" | tr : _)\" ;;\n\
             esac\n",
            store = dir.display()
        );
        std::fs::write(&cli, script).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let archive = dir.join("thread.tar");
        std::fs::write(&archive, "sha256:thread").unwrap();
        LocalImages {
            docker_cli: cli,
            docker_socket: dir.join("docker.sock"),
            archives: BTreeMap::from([("sha256:thread".into(), archive)]),
        }
    }

    #[tokio::test]
    async fn the_first_create_loads_the_image_once_and_others_pass_through() {
        let dir = tempfile::tempdir().unwrap();
        let images = fake_docker(dir.path());
        let loads = || std::fs::read_to_string(dir.path().join("loads")).unwrap_or_default();
        images.ensure("sha256:workspace").await.unwrap();
        assert_eq!(loads(), "", "an image without an archive is never loaded");
        images.ensure("sha256:thread").await.unwrap();
        images.ensure("sha256:thread").await.unwrap();
        assert_eq!(loads(), "load\n", "a present image is not loaded again");
    }

    #[tokio::test]
    async fn an_archive_without_the_image_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let images = fake_docker(dir.path());
        std::fs::write(&images.archives["sha256:thread"], "sha256:other").unwrap();
        let refused = images.ensure("sha256:thread").await.unwrap_err();
        assert_eq!(refused.1, "sandbox_image_unavailable");
    }
}
