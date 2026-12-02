//! Owner images a local install loads into Docker on first use.
//!
//! A local install keeps the delivery thread image as a `docker save` archive and
//! does not load it at install time: loaded, it takes about 7.5 GB of Docker's disk,
//! which a person who only talks to Chief never needs. The first create of a sandbox
//! from that image starts loading it in the background and is refused at once as
//! `sandbox_image_preparing` (503), which the lifecycle owner retries under its usual
//! backoff. The load takes about a minute; creates that arrive meanwhile get the same
//! answer, and the first one after it finds the image and goes on. No request waits on
//! the load and no lock is held while it runs, so other sandboxes start as before.
//! Hosted and Standalone deployments configure nothing here and are unchanged.
use crate::ApiError;
use axum::http::StatusCode;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock},
};

/// How to reach Docker, and the archive to load for each image that may be absent.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalImages {
    pub docker_cli: PathBuf,
    pub docker_socket: PathBuf,
    /// Image reference (as an owner placement names it) to its `docker save` archive.
    pub archives: BTreeMap<String, PathBuf>,
}

/// Held by the one load under way.
static LOADING: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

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

    /// Ok when `image` needs no archive or is in Docker. Otherwise starts loading it,
    /// unless a load is already under way, and answers that it is being prepared.
    pub async fn ensure(&self, image: &str) -> Result<(), ApiError> {
        let Some(archive) = self.archives.get(image) else {
            return Ok(());
        };
        if self.present(image).await {
            return Ok(());
        }
        if let Ok(loading) = LOADING.clone().try_lock_owned() {
            let (images, image, archive) = (self.clone(), image.to_owned(), archive.clone());
            tokio::spawn(async move {
                images.load(&image, &archive).await;
                drop(loading);
            });
        }
        Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "sandbox_image_preparing",
        ))
    }

    async fn load(&self, image: &str, archive: &Path) {
        if self.present(image).await {
            return;
        }
        tracing::info!(image, "loading the delivery sandbox image into Docker");
        let started = std::time::Instant::now();
        match self
            .docker()
            .args(["load", "--quiet", "--input"])
            .arg(archive)
            .output()
            .await
        {
            Ok(output) if output.status.success() && self.present(image).await => {
                tracing::info!(
                    image,
                    seconds = started.elapsed().as_secs(),
                    "loaded the delivery sandbox image"
                );
            }
            Ok(output) => tracing::error!(
                image,
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "the delivery sandbox image could not be loaded; the next create tries again"
            ),
            Err(error) => tracing::error!(
                image,
                %error,
                "the delivery sandbox image could not be loaded; the next create tries again"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in `docker` that keeps loaded images as files in its own folder; a load
    /// takes half a second.
    fn fake_docker(dir: &Path) -> LocalImages {
        let cli = dir.join("docker");
        let script = format!(
            "#!/bin/sh\nset -eu\nstore={store}\ncase \"$1\" in\n\
             image) [ -f \"$store/$(echo \"$5\" | tr : _)\" ] ;;\n\
             load) echo load >> \"$store/loads\"; sleep 0.5; touch \"$store/$(cat \"$4\" | tr : _)\" ;;\n\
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

    async fn until_free() {
        let _ = LOADING.clone().lock_owned().await;
    }

    // One test, so the process-wide load lock is not shared between tests running at once.
    #[tokio::test]
    async fn the_first_create_starts_one_load_and_answers_preparing_until_it_is_done() {
        let dir = tempfile::tempdir().unwrap();
        let images = fake_docker(dir.path());
        let loads = || std::fs::read_to_string(dir.path().join("loads")).unwrap_or_default();
        images.ensure("sha256:workspace").await.unwrap();
        assert_eq!(loads(), "", "an image without an archive is never loaded");

        let started = std::time::Instant::now();
        let first = images.ensure("sha256:thread").await.unwrap_err();
        assert_eq!(first.1, "sandbox_image_preparing");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(400),
            "the create does not wait for the load"
        );
        let again = images.ensure("sha256:thread").await.unwrap_err();
        assert_eq!(
            again.1, "sandbox_image_preparing",
            "a create during the load"
        );
        until_free().await;
        images.ensure("sha256:thread").await.unwrap();
        assert_eq!(
            loads(),
            "load\n",
            "one load for both creates, none once present"
        );

        // An archive that does not hold the image never lets the create through.
        let dir = tempfile::tempdir().unwrap();
        let images = fake_docker(dir.path());
        std::fs::write(&images.archives["sha256:thread"], "sha256:other").unwrap();
        assert!(images.ensure("sha256:thread").await.is_err());
        until_free().await;
        let refused = images.ensure("sha256:thread").await.unwrap_err();
        assert_eq!(refused.1, "sandbox_image_preparing");
    }
}
