//! Verified preparation files travel with an owner-authorized thread boot.
use crate::sandbox_owner::{BOOT, Owner, boot, placement::Authority};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

pub(in crate::sandbox_owner) async fn observe(
    placement: &dyn super::placement::Placement,
    authority: &Authority,
    name: &str,
    sandbox: &str,
) -> Value {
    let observation = async {
        let bytes = placement
            .capture(
                authority,
                name,
                sandbox,
                vec![
                    "/usr/bin/python3".into(),
                    "/usr/local/lib/system/dependency-preparation/preparation.py".into(),
                    "status".into(),
                ],
            )
            .await?;
        ensure!(bytes.len() <= 65536, "preparation status is too large");
        serde_json::from_slice::<Value>(&bytes).map_err(anyhow::Error::from)
    };
    match tokio::time::timeout(Duration::from_secs(5), observation).await {
        Ok(Ok(value)) => value,
        _ => {
            serde_json::json!({"status":"installing_normally","reason":"Preparation status is unavailable."})
        }
    }
}

impl Owner {
    pub(in crate::sandbox_owner) async fn place_preparations(
        &self,
        thread: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        files: &boot::Files,
    ) {
        let started = Instant::now();
        let operation = self.preparation_files(thread, authority, name, id, files, started);
        match tokio::time::timeout(STARTUP_ALLOWANCE, operation).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%thread, %error, "dependency artifacts unavailable; using ordinary installation")
            }
            Err(_) => {
                tracing::warn!(%thread, "dependency artifact restoration timed out; using ordinary installation")
            }
        }
    }

    async fn preparation_files(
        &self,
        thread: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        files: &boot::Files,
        started: Instant,
    ) -> Result<()> {
        let url = format!(
            "{}/internal/dependency-preparations/threads/{thread}",
            self.config.system_url.trim_end_matches('/')
        );
        let token = self.config.identity.bearer().await?;
        let mut response = self
            .http
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len().saturating_add(chunk.len()) <= 8 * 1024 * 1024,
                "preparation index exceeds its allowance"
            );
            bytes.extend_from_slice(&chunk);
        }
        let listing: Value = serde_json::from_slice(&bytes)?;
        let Some(base) = listing["base_image"].as_str() else {
            return Ok(());
        };
        ensure!(
            transfer_size(&listing, base)? <= TRANSFER_ALLOWANCE,
            "preparation artifacts exceed transfer allowance"
        );
        let root = files.path("dependencies");
        tokio::fs::create_dir_all(&root).await?;
        tokio::fs::write(root.join("base-image"), base).await?;
        let mut restored = Vec::new();
        for entry in listing["preparations"].as_array().into_iter().flatten() {
            if entry["preparation"]["base_image"] != base {
                continue;
            }
            let build = entry["build_id"]
                .as_str()
                .context("preparation build identity")?;
            ensure!(digest(build), "invalid preparation build identity");
            let directory = root.join(build);
            tokio::fs::create_dir_all(&directory).await?;
            for artifact in entry["artifacts"].as_array().into_iter().flatten() {
                let file_name = artifact["name"]
                    .as_str()
                    .context("preparation artifact name")?;
                ensure!(
                    matches!(file_name, "manifest.json" | "dependencies.tar.gz"),
                    "unexpected preparation artifact"
                );
                let sha = artifact["sha256"].as_str().context("artifact digest")?;
                let size = artifact["size"].as_u64().context("artifact size")?;
                ensure!(digest(sha), "invalid preparation artifact digest");
                let mut response = self
                    .http
                    .get(format!("{url}/artifacts/{build}/{sha}"))
                    .bearer_auth(&token)
                    .send()
                    .await?
                    .error_for_status()?;
                ensure!(
                    response.content_length() == Some(size),
                    "preparation artifact length changed"
                );
                let mut file = tokio::fs::File::create(directory.join(file_name)).await?;
                let mut hash = Sha256::new();
                let mut received = 0u64;
                while let Some(chunk) = response.chunk().await? {
                    received += chunk.len() as u64;
                    ensure!(received <= size, "preparation artifact exceeded its size");
                    hash.update(&chunk);
                    file.write_all(&chunk).await?;
                }
                ensure!(
                    received == size && format!("{:x}", hash.finalize()) == sha,
                    "preparation artifact is corrupt"
                );
                file.flush().await?;
            }
            restored.push(entry.clone());
        }
        // Upload data without a commit marker. Interrupted uploads cannot restore.
        self.placement
            .upload_tree(authority, name, id, &root, &format!("{BOOT}/dependencies"))
            .await?;
        // Clone and checkpoint time is unrelated to the bounded dependency transfer.
        let (marker, restore) = commit_budget(started.elapsed())
            .context("dependency transfer exhausted its startup allowance")?;
        tokio::fs::write(
            root.join("remaining-seconds"),
            restore.as_secs_f64().to_string(),
        )
        .await?;
        tokio::fs::write(root.join("index.json"), serde_json::to_vec(&restored)?).await?;
        tokio::time::timeout(marker, async {
            for file in ["remaining-seconds", "index.json"] {
                self.placement
                    .upload(
                        authority,
                        name,
                        id,
                        &root.join(file),
                        &format!("{BOOT}/dependencies/{file}"),
                    )
                    .await?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .with_context(|| {
            format!(
                "dependency commit marker timed out after {} ms with {} prepared builds",
                marker.as_millis(),
                restored.len()
            )
        })??;
        Ok(())
    }
}

/// The most one start transfers. A larger listing is not fetched in part: nothing is used
/// until all of it arrived.
const TRANSFER_ALLOWANCE: u64 = 2 * 1024 * 1024 * 1024;

/// What the listing's artifacts for `base` weigh together, known before the first download.
fn transfer_size(listing: &Value, base: &str) -> Result<u64> {
    let entries = listing["preparations"].as_array().into_iter().flatten();
    entries
        .filter(|entry| entry["preparation"]["base_image"] == base)
        .flat_map(|entry| entry["artifacts"].as_array().into_iter().flatten())
        .try_fold(0u64, |total, artifact| {
            let size = artifact["size"].as_u64().context("artifact size")?;
            total.checked_add(size).context("artifact size overflow")
        })
}

/// What the owner's transfer, the commit marker and the sandbox's restore may take together.
const STARTUP_ALLOWANCE: Duration = Duration::from_secs(30);

/// The most the commit marker may take: two small files, one gateway call each.
///
/// Foundry, as read on 12 November 2026: at the last start of 18 thread sandboxes the
/// two calls took 0.38 to 0.95 seconds together (the files' write times in each
/// sandbox), and a one-second limit discarded the transfer on two more starts, one of
/// them on a host that was busy with builds.
const MARKER_ALLOWANCE: Duration = Duration::from_secs(5);

/// Divides what the transfer left of the startup allowance into the time the commit
/// marker may take and the time the sandbox may then spend on its restore. The marker
/// takes at most half of what is left, so a slow transfer still leaves the restore its
/// share. `None` when the transfer used the whole allowance.
fn commit_budget(transfer: Duration) -> Option<(Duration, Duration)> {
    let left = STARTUP_ALLOWANCE
        .checked_sub(transfer)
        .filter(|left| !left.is_zero())?;
    let marker = MARKER_ALLOWANCE.min(left / 2);
    Some((marker, left - marker))
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::{MARKER_ALLOWANCE, STARTUP_ALLOWANCE, commit_budget, transfer_size};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn a_transfer_counts_every_artifact_for_its_image() {
        let build = |image: &str, sizes: [u64; 2]| {
            json!({"preparation": {"base_image": image},
                "artifacts": sizes.map(|size| json!({"size": size}))})
        };
        let listing = json!({"preparations": [
            build("one", [1, 20]), build("other", [u64::MAX, 7]), build("one", [300, 4000]),
        ]});
        assert_eq!(transfer_size(&listing, "one").unwrap(), 4321);
        assert_eq!(transfer_size(&json!({}), "one").unwrap(), 0);
        let endless = json!({"preparations": [build("one", [u64::MAX, 1])]});
        assert!(transfer_size(&endless, "one").is_err());
        let unknown = json!({"preparations": [{"preparation": {"base_image": "one"},
            "artifacts": [{"name": "manifest.json"}]}]});
        assert!(transfer_size(&unknown, "one").is_err());
    }

    #[test]
    fn the_marker_gets_its_allowance_and_the_restore_gets_the_rest() {
        // Foundry's usual transfer of an empty listing: one gateway call.
        let transfer = Duration::from_millis(300);
        let (marker, restore) = commit_budget(transfer).unwrap();
        assert_eq!(marker, MARKER_ALLOWANCE);
        assert_eq!(restore, Duration::from_millis(24_700));
        // Two gateway calls of several hundred milliseconds each fit with room to spare.
        assert!(marker >= Duration::from_secs(3));
    }

    #[test]
    fn the_parts_never_exceed_the_startup_allowance() {
        for millis in [0, 1, 300, 12_000, 20_000, 24_999, 25_000, 27_000, 29_999] {
            let transfer = Duration::from_millis(millis);
            let (marker, restore) = commit_budget(transfer).unwrap();
            assert_eq!(transfer + marker + restore, STARTUP_ALLOWANCE, "{millis}");
            assert!(marker <= MARKER_ALLOWANCE, "{millis}");
            // The sandbox refuses an allowance that is not above zero and at most 30.
            assert!(
                !restore.is_zero() && restore <= STARTUP_ALLOWANCE,
                "{millis}"
            );
        }
    }

    #[test]
    fn a_slow_transfer_shares_what_is_left() {
        let (marker, restore) = commit_budget(Duration::from_secs(27)).unwrap();
        assert_eq!(marker, Duration::from_millis(1_500));
        assert_eq!(restore, Duration::from_millis(1_500));
    }

    #[test]
    fn a_transfer_that_used_the_allowance_has_no_budget() {
        assert_eq!(commit_budget(STARTUP_ALLOWANCE), None);
        assert_eq!(commit_budget(Duration::from_secs(31)), None);
    }
}
