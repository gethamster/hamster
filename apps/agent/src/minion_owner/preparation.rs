//! Verified preparation files travel with an owner-authorized thread boot.
use super::{Owner, boot, placement::Authority};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

impl Owner {
    pub(super) async fn observe_preparation(
        &self,
        thread: &str,
        name: &str,
        sandbox: &str,
    ) -> Value {
        let observation = async {
            let authority = self.authority(thread)?;
            let bytes = self
                .placement
                .capture(
                    &authority,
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

    pub(super) async fn place_preparations(
        &self,
        thread: &str,
        authority: &Authority,
        name: &str,
        id: &str,
        files: &boot::Files,
    ) {
        let started = Instant::now();
        let operation = self.preparation_files(thread, authority, name, id, files, started);
        match tokio::time::timeout(Duration::from_secs(30), operation).await {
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
        let root = files.path("dependencies");
        tokio::fs::create_dir_all(&root).await?;
        tokio::fs::write(root.join("base-image"), base).await?;
        let mut restored = Vec::new();
        let mut total = 0u64;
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
                total = total.checked_add(size).context("artifact size overflow")?;
                ensure!(
                    total <= 2 * 1024 * 1024 * 1024,
                    "preparation artifacts exceed transfer allowance"
                );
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
            .upload_tree(
                authority,
                name,
                id,
                &root,
                "/sandbox/.system-minion/boot/dependencies",
            )
            .await?;
        // Reserve one second for committing the two small metadata files. Clone
        // and checkpoint time is unrelated to the bounded dependency transfer.
        let remaining = 29.0 - started.elapsed().as_secs_f64();
        ensure!(
            remaining > 0.0,
            "dependency transfer exhausted its startup allowance"
        );
        tokio::fs::write(root.join("remaining-seconds"), remaining.to_string()).await?;
        tokio::fs::write(root.join("index.json"), serde_json::to_vec(&restored)?).await?;
        tokio::time::timeout(Duration::from_secs(1), async {
            for file in ["remaining-seconds", "index.json"] {
                self.placement
                    .upload(
                        authority,
                        name,
                        id,
                        &root.join(file),
                        &format!("/sandbox/.system-minion/boot/dependencies/{file}"),
                    )
                    .await?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("dependency commit marker timed out")??;
        Ok(())
    }
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
