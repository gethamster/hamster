//! Owner images a local install loads into Docker when a sandbox needs them.
//!
//! A local install keeps the delivery thread image as a `docker save` archive and
//! does not load it at install time: loaded, it takes about 7.5 GB of Docker's disk,
//! which a person who only talks to Chief never needs. It also hands over the
//! workspace image's archive, so a workspace image that left Docker (a person's
//! `docker image prune` or a disk cleaner) is loaded again. The create of a sandbox
//! from an image that is not in Docker starts loading it in the background and is
//! refused at once as `sandbox_image_preparing` (503), which the lifecycle owner
//! retries under its usual backoff. The load takes up to about a minute; creates
//! that arrive meanwhile get the same answer, and the first one after it finds the
//! image and goes on. No request waits on the load and no lock is held while it
//! runs, so other sandboxes start as before. A loaded image gets a tag
//! ([`local_tag`]): Docker loads a saved image without one, and a dangling-image
//! prune removes untagged images. Hosted and Standalone deployments configure
//! nothing here and are unchanged.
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

/// The tag a local install gives an owner image it loads, so a dangling-image prune
/// (`docker image prune`) keeps it. `None` for a reference that is not a digest.
pub fn local_tag(image: &str) -> Option<String> {
    let hex = image.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("hamster-local/sandbox:{hex}"))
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

    /// Tags `image` with [`local_tag`]. A failed tag is logged: the image still runs,
    /// and the next start of the install tags it again.
    async fn tag(&self, image: &str) {
        let Some(tag) = local_tag(image) else {
            return;
        };
        match self
            .docker()
            .args(["image", "tag", image, &tag])
            .output()
            .await
        {
            Ok(output) if output.status.success() => {}
            Ok(output) => tracing::warn!(
                image,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "the loaded sandbox image could not be tagged; a dangling-image prune can remove it"
            ),
            Err(error) => tracing::warn!(
                image,
                %error,
                "the loaded sandbox image could not be tagged; a dangling-image prune can remove it"
            ),
        }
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
        tracing::info!(image, "loading the sandbox image into Docker");
        let started = std::time::Instant::now();
        match self
            .docker()
            .args(["load", "--quiet", "--input"])
            .arg(archive)
            .output()
            .await
        {
            Ok(output) if output.status.success() && self.present(image).await => {
                self.tag(image).await;
                tracing::info!(
                    image,
                    seconds = started.elapsed().as_secs(),
                    "loaded the sandbox image"
                );
            }
            Ok(output) => tracing::error!(
                image,
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr),
                "the sandbox image could not be loaded; the next create tries again"
            ),
            Err(error) => tracing::error!(
                image,
                %error,
                "the sandbox image could not be loaded; the next create tries again"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const THREAD: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

    /// A stand-in `docker` that keeps loaded images as files in its own folder and
    /// records each tag; a load takes half a second.
    fn fake_docker(dir: &Path) -> LocalImages {
        let cli = dir.join("docker");
        let script = format!(
            "#!/bin/sh\nset -eu\nstore={store}\ncase \"$1 $2\" in\n\
             'image inspect') [ -f \"$store/$(echo \"$5\" | tr : _)\" ] ;;\n\
             'image tag') echo \"$3 $4\" >> \"$store/tags\" ;;\n\
             load*) echo load >> \"$store/loads\"; sleep 0.5; touch \"$store/$(cat \"$4\" | tr : _)\" ;;\n\
             esac\n",
            store = dir.display()
        );
        std::fs::write(&cli, script).expect("write image CLI");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))
            .expect("make CLI executable");
        let archive = dir.join("thread.tar");
        std::fs::write(&archive, THREAD).expect("write test archive");
        LocalImages {
            docker_cli: cli,
            docker_socket: dir.join("docker.sock"),
            archives: BTreeMap::from([(THREAD.into(), archive)]),
        }
    }

    async fn until_free() {
        let _ = LOADING.clone().lock_owned().await;
    }

    // One test, so the process-wide load lock is not shared between tests running at once.
    #[tokio::test]
    async fn the_first_create_starts_one_load_tags_it_and_answers_preparing_until_it_is_done() {
        let dir = tempfile::tempdir().expect("test directory");
        let images = fake_docker(dir.path());
        let loads = || std::fs::read_to_string(dir.path().join("loads")).unwrap_or_default();
        images
            .ensure("sha256:workspace")
            .await
            .expect("workspace image");
        assert_eq!(loads(), "", "an image without an archive is never loaded");

        let started = std::time::Instant::now();
        let first = images
            .ensure(THREAD)
            .await
            .expect_err("first import must fail");
        assert_eq!(first.1, "sandbox_image_preparing");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(400),
            "the create does not wait for the load"
        );
        let again = images.ensure(THREAD).await.expect_err("retry must fail");
        assert_eq!(
            again.1, "sandbox_image_preparing",
            "a create during the load"
        );
        until_free().await;
        images.ensure(THREAD).await.expect("thread image");
        assert_eq!(
            loads(),
            "load\n",
            "one load for both creates, none once present"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tags")).expect("read tags"),
            format!("{THREAD} hamster-local/sandbox:{}\n", &THREAD[7..]),
            "the loaded image is tagged, so a dangling-image prune keeps it"
        );

        // An archive that does not hold the image never lets the create through.
        let dir = tempfile::tempdir().expect("test directory");
        let images = fake_docker(dir.path());
        std::fs::write(&images.archives[THREAD], "sha256:other").expect("write mismatched archive");
        assert!(images.ensure(THREAD).await.is_err());
        until_free().await;
        let refused = images
            .ensure(THREAD)
            .await
            .expect_err("reject mismatched digest");
        assert_eq!(refused.1, "sandbox_image_preparing");
    }

    #[test]
    fn only_a_digest_gets_a_local_tag() {
        assert_eq!(
            local_tag(THREAD).as_deref(),
            Some(
                "hamster-local/sandbox:1111111111111111111111111111111111111111111111111111111111111111"
            )
        );
        assert_eq!(local_tag("ghcr.io/example/image:latest"), None);
        assert_eq!(local_tag("sha256:short"), None);
    }
}
