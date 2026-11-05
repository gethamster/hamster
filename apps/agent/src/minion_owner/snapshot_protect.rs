//! The owner-trusted files of the thread image that a snapshot recipe must not
//! change.
//!
//! A recipe runs as root at build time, and every member's threads in the
//! project start from the snapshot. The binaries that get a member's model or
//! GitHub credentials through the gateway (the thread policy's `binaries:`), the
//! thread entry and the files it reads, the dynamic loader's preload list and
//! the CA bundle must therefore stay exactly as the thread image has them. The
//! builder compares each path below in the thread image and in the built
//! stages, through the build daemon (`docker cp`, so nothing in the built image
//! takes part in the comparison), and fails the build or trial when one was
//! changed, added or removed. It also compares the image config fields that
//! decide how a sandbox starts (sandbox access refuses those changes on push).
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

/// The owner-trusted paths, from `sandboxes/environments/Dockerfile`
/// (`thread-minion`), `thread-minion/entry.sh` and the `binaries:` of
/// `thread-minion/policy.yaml`. A directory counts with everything in it; a
/// path the thread image lacks must stay absent.
pub const PROTECTED: &[&str] = &[
    // Credentialed binaries (thread policy `binaries:`).
    "/usr/local/bin/system-agent",
    "/usr/local/bin/claude",
    "/usr/local/bin/codex",
    "/usr/local/bin/codex-code-mode-host",
    "/usr/local/bin/cursor-agent",
    "/opt/cursor-agent",
    "/usr/bin/git",
    "/usr/lib/git-core",
    "/usr/bin/gh",
    // The thread entry, its shell, and what it sources. (The example app it
    // copies, /usr/local/share/system-minion/app, is the recipe's to replace.)
    "/usr/local/bin/system-minion-entry",
    "/usr/bin/sh",
    "/usr/bin/dash",
    "/usr/local/bin/adam-openshell-file",
    "/usr/local/share/system-minion/model.env",
    "/usr/local/share/system-minion/source.sha256",
    "/usr/local/share/system-minion/binary.sha256",
    "/usr/local/share/system-minion/tools.sha256",
    // Process-wide loading and trust.
    "/etc/ld.so.preload",
    "/etc/ssl/certs/ca-certificates.crt",
];

/// Prints the image config fields that decide how a sandbox starts (one
/// `config` line), then `<path> <sha256>` for each path argument: the hash of
/// the daemon's `docker cp` stream of that path in the image (metadata and
/// content), or of `FAILED` when the image has no such path. Arguments: the
/// image, then the paths.
pub const LISTING: &str = r#"set -u
image=$1; shift
docker image inspect --format 'config {{json .Config.User}} {{json .Config.Entrypoint}} {{json .Config.Cmd}} {{json .Config.Env}} {{json .Config.WorkingDir}}' "$image" || exit 10
container=$(docker create --network none "$image" /protected-listing) || exit 10
for path in "$@"; do
  sum=$( (docker cp "$container:$path" - 2>/dev/null || echo FAILED) | sha256sum | cut -d' ' -f1)
  printf '%s %s\n' "$path" "$sum"
done
docker rm -f "$container" >/dev/null 2>&1
"#;

/// The [`LISTING`] hash of a path the image does not have.
fn absent_hash() -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(b"FAILED\n"))
}

/// One parsed [`LISTING`]: the config line and the hash of each path.
fn parse(listing: &str) -> Result<(String, BTreeMap<String, String>)> {
    let mut config = None;
    let mut paths = BTreeMap::new();
    for line in listing.lines() {
        if let Some(fields) = line.strip_prefix("config ") {
            config = Some(fields.to_owned());
        } else if let Some((path, hash)) = line.rsplit_once(' ') {
            paths.insert(path.to_owned(), hash.to_owned());
        }
    }
    let config = config.context("the listing has no image config")?;
    for path in PROTECTED {
        ensure!(
            paths.get(*path).is_some_and(|hash| hash.len() == 64),
            "the listing has no hash for {path}"
        );
    }
    Ok((config, paths))
}

/// What the built image changes against the thread image, one line per
/// changed path (and one for the start config); empty when nothing protected
/// changed. A listing that lacks a protected path is an error (fail closed).
pub fn changes(thread: &str, built: &str) -> Result<Vec<String>> {
    let (thread_config, thread_paths) = parse(thread).context("the thread image listing")?;
    let (built_config, built_paths) = parse(built).context("the built image listing")?;
    let absent = absent_hash();
    let mut changes = Vec::new();
    for path in PROTECTED {
        let (before, after) = (&thread_paths[*path], &built_paths[*path]);
        if before == after {
            continue;
        }
        let what = if *after == absent {
            "removes"
        } else if *before == absent {
            "adds"
        } else {
            "changes"
        };
        changes.push(format!("{what} {path}"));
    }
    if thread_config != built_config {
        changes.push(
            "changes how the sandbox starts (image User, Entrypoint, Cmd, Env or WorkingDir)"
                .to_owned(),
        );
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(config: &str, overrides: &[(&str, &str)]) -> String {
        let mut text = format!("config {config}\n");
        for path in PROTECTED {
            let hash = overrides
                .iter()
                .find(|(changed, _)| changed == path)
                .map_or_else(|| "a".repeat(64), |(_, hash)| (*hash).to_owned());
            text.push_str(&format!("{path} {hash}\n"));
        }
        text
    }

    #[test]
    fn a_recipe_that_changes_adds_or_removes_a_protected_path_is_named() {
        let config = r#""sandbox" null ["/bin/sleep","infinity"] ["PATH=/usr/bin"] "/sandbox""#;
        let thread = listing(config, &[("/etc/ld.so.preload", &absent_hash())]);
        assert!(changes(&thread, &thread).unwrap().is_empty());
        let built = listing(
            config,
            &[
                ("/usr/local/bin/claude", &"b".repeat(64)),
                ("/usr/local/bin/codex", &absent_hash()),
                ("/etc/ld.so.preload", &"c".repeat(64)),
            ],
        );
        assert_eq!(
            changes(&thread, &built).unwrap(),
            [
                "changes /usr/local/bin/claude",
                "removes /usr/local/bin/codex",
                "adds /etc/ld.so.preload"
            ]
        );
        let preload = r#""sandbox" null ["/bin/sleep","infinity"] ["PATH=/usr/bin","LD_PRELOAD=/x.so"] "/sandbox""#;
        assert_eq!(
            changes(
                &thread,
                &listing(preload, &[("/etc/ld.so.preload", &absent_hash())])
            )
            .unwrap()
            .len(),
            1
        );
    }

    #[test]
    fn an_incomplete_listing_fails_closed() {
        let thread = listing("x", &[]);
        let truncated: String = thread
            .lines()
            .take(3)
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(changes(&thread, &truncated).is_err());
        assert!(changes(&thread, "").is_err());
    }
}
