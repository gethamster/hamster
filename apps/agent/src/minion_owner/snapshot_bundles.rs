//! The sources of a snapshot build, as git bundles from Studio.
//!
//! A build (`sb-`) or verify (`sv-`) sandbox holds no source credential (hosted
//! Kata refuses a placement with one). Studio fetches each repository, and each
//! GitHub git dependency, with its own credential and serves it as a git
//! bundle to the owner (`/internal/project-snapshots/source`); the owner copies
//! the bundle into the sandbox, where [`CLONE`] and [`MIRROR`] read it.
use super::{Builder, Job, Repository, Session, journal};
use crate::minion_owner::snapshot_stages::{self as stages, BUNDLES, CLONE, MIRROR};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

/// The largest bundle the owner downloads; Studio refuses more.
const MAX_BUNDLE: u64 = 4 * 1024 * 1024 * 1024;
/// The longest the download waits for the next chunk once Studio answers.
const IDLE: Duration = Duration::from_secs(120);

/// How a bundle request ended.
pub(super) enum Fetched {
    Bundle,
    /// Studio could not fetch it (for a git dependency: not reported as fatal).
    Refused(String),
}

impl Builder {
    /// Downloads the bundle `request` names to `path`. Studio fetches before it
    /// answers, so the wait for the answer is bounded only by `time`.
    async fn source_bundle(&self, request: Value, path: &Path, time: Duration) -> Result<Fetched> {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;
        let response = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .build()?
            .post(format!(
                "{}/internal/project-snapshots/source",
                self.system_url.trim_end_matches('/')
            ))
            .timeout(time)
            .bearer_auth(self.identity.bearer().await?)
            .json(&request)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Ok(Fetched::Refused(format!(
                "Studio returned {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }
        ensure!(
            response
                .content_length()
                .is_none_or(|length| length <= MAX_BUNDLE),
            "the source bundle is too large"
        );
        let mut file = tokio::fs::File::create(path).await?;
        let mut size = 0u64;
        let mut body = response.bytes_stream();
        while let Some(chunk) = tokio::time::timeout(IDLE, body.next())
            .await
            .context("the source download stalled")?
        {
            let chunk = chunk?;
            size += chunk.len() as u64;
            ensure!(size <= MAX_BUNDLE, "the source bundle is too large");
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(Fetched::Bundle)
    }
}

impl Session<'_> {
    /// Downloads the bundle `request` names and copies it into the sandbox as
    /// `<BUNDLES>/<name>.bundle`; returns that path.
    async fn upload_bundle(
        &self,
        job: &Job,
        request: Value,
        name: &str,
    ) -> Result<std::result::Result<String, String>> {
        let scratch = &self.builder.scratch;
        tokio::fs::create_dir_all(scratch).await?;
        let local = scratch.join(format!("{}.{name}.bundle", job.project.simple()));
        let fetched = self
            .builder
            .source_bundle(request, &local, self.remaining()?)
            .await;
        let result = match fetched {
            Ok(Fetched::Bundle) => {
                let remote = format!("{BUNDLES}/{name}.bundle");
                self.upload_file(&local, &remote).await.map(|()| Ok(remote))
            }
            Ok(Fetched::Refused(reason)) => Ok(Err(reason)),
            Err(error) => Err(error),
        };
        let _ = tokio::fs::remove_file(&local).await;
        result
    }

    /// Copies `repository` (at `commit`, `-` for the default branch tip) into
    /// `<root>/<dir>` with [`CLONE`]; returns its exit code and output.
    pub(super) async fn clone_source(
        &self,
        job: &Job,
        repository: &Repository,
        dir: &str,
        commit: &str,
        recipe: &str,
        root: &str,
    ) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let mut request =
            json!({"projectId": job.project, "repositoryId": repository.repository_id});
        if commit != "-" {
            request["commit"] = json!(commit);
        }
        let bundle = match self.upload_bundle(job, request, dir).await? {
            Ok(bundle) => bundle,
            Err(reason) => return Ok((1, Vec::new(), reason.into_bytes())),
        };
        self.output(CLONE, &[&bundle, dir, commit, recipe, root])
            .await
    }

    /// Mirrors the git dependencies `GIT_DEPENDENCIES` found in the stage
    /// `dir` with [`MIRROR`]: one bundle per dependency repository. Returns
    /// the mirror report.
    pub(super) async fn mirror_bundles(
        &self,
        job: &Job,
        dir: &str,
        dependencies: &[stages::GitDependency],
    ) -> Result<Vec<u8>> {
        let mut args: Vec<String> = vec![dir.to_owned()];
        // `dependencies` is sorted, so each repository's commits are adjacent.
        for (index, group) in dependencies
            .chunk_by(|a, b| a.repository == b.repository)
            .enumerate()
        {
            let repository = &group[0].repository;
            let commits: Vec<&str> = group.iter().map(|d| d.commit.as_str()).collect();
            let request = json!({"projectId": job.project,
                "dependency": {"repository": repository, "commits": commits}});
            let bundle = match self
                .upload_bundle(job, request, &format!("{dir}-dependency-{index}"))
                .await?
            {
                Ok(bundle) => bundle,
                Err(reason) => {
                    journal(
                        json!({"event": "git_dependency_refused", "project": job.project,
                        "dependency": repository, "reason": reason}),
                    );
                    "-".to_owned()
                }
            };
            for commit in commits {
                args.extend([repository.clone(), commit.to_owned(), bundle.clone()]);
            }
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, stdout, stderr) = self.output(MIRROR, &args).await?;
        ensure!(
            code == 0,
            "mirroring the git dependencies of {dir} failed: {}",
            String::from_utf8_lossy(&stderr)
        );
        Ok(stdout)
    }
}
