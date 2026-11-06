use super::*;
use std::io;

fn arguments(command: &Command) -> Vec<String> {
    assert_eq!(command.get_program(), "gh");
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "GH_HOST"
                && value == Some(std::ffi::OsStr::new("github.com")))
    );
    command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn private_track_discovery_and_download_use_authenticated_github_cli() -> Result<()> {
    let source = GithubStorage::new("local", None)?;
    let mut calls = Vec::new();
    let mut runner = |command: &mut Command,
                      limit: u64,
                      _: Duration,
                      output: &mut dyn Write|
     -> Result<u64> {
        let args = arguments(command);
        let bytes = match calls.len() {
            0 => {
                assert_eq!(
                    args,
                    ["api", "repos/gethamster/oss-system/releases?per_page=100"]
                );
                serde_json::to_vec(&serde_json::json!([
                    {"tag_name":"binary","draft":false,"prerelease":false,"published_at":"2026-11-01T02:00:00Z","assets":[]},
                    {"tag_name":"tracks-v1","draft":false,"prerelease":false,"published_at":"2026-11-01T01:00:00Z","assets":[{"name":"tracks.json","browser_download_url":"https://github.com/gethamster/oss-system/releases/download/tracks-v1/tracks.json"}]}
                ]))?
            }
            1 => {
                assert_eq!(
                    args,
                    ["api", "repos/gethamster/system/releases/tags/tracks-v1"]
                );
                br#"{"assets":[{"name":"tracks.json","size":6}]}"#.to_vec()
            }
            2 => {
                assert_eq!(
                    args,
                    [
                        "release",
                        "download",
                        "tracks-v1",
                        "--repo",
                        "https://github.com/gethamster/system",
                        "--pattern",
                        "tracks.json",
                        "--output",
                        "-"
                    ]
                );
                b"signed".to_vec()
            }
            _ => panic!("unexpected download"),
        };
        ensure!(bytes.len() as u64 <= limit, "fixture exceeds limit");
        calls.push(args);
        output.write_all(&bytes)?;
        Ok(bytes.len() as u64)
    };
    let mut output = Vec::new();
    assert!(source.fetch_tracks_with(64, &mut output, &mut runner)?);
    assert_eq!(output, b"signed");
    assert_eq!(calls.len(), 3);
    Ok(())
}

#[test]
fn both_exact_repository_aliases_use_private_asset_download() -> Result<()> {
    let source = GithubStorage::new("local", None)?;
    for repository in ["system", "oss-system"] {
        let mut calls = 0;
        let mut runner =
            |command: &mut Command, _: u64, _: Duration, output: &mut dyn Write| -> Result<u64> {
                let args = arguments(command);
                let bytes = if calls == 0 {
                    assert_eq!(args, ["api", "repos/gethamster/system/releases/tags/v1"]);
                    br#"{"assets":[{"name":"archive.tar.gz","size":3}]}"#.as_slice()
                } else {
                    assert_eq!(args[0..3], ["release", "download", "v1"]);
                    b"abc"
                };
                calls += 1;
                output.write_all(bytes)?;
                Ok(bytes.len() as u64)
            };
        let mut output = Vec::new();
        assert!(source.fetch_uri_with(
            &format!(
                "https://github.com/gethamster/{repository}/releases/download/v1/archive.tar.gz"
            ),
            3,
            &mut output,
            &mut runner
        )?);
        assert_eq!(output, b"abc");
        assert_eq!(calls, 2);
    }
    Ok(())
}

#[test]
fn private_asset_timeout_uses_verified_size_and_keeps_metadata_deadline() -> Result<()> {
    let source = GithubStorage::new("local", None)?;
    for (size, seconds) in [(0, 300), (1, 301), (1_649_211_429, 1873)] {
        let mut calls = 0;
        let mut runner = |command: &mut Command,
                          _: u64,
                          timeout: Duration,
                          output: &mut dyn Write|
         -> Result<u64> {
            arguments(command);
            calls += 1;
            if calls == 1 {
                assert_eq!(timeout, Duration::from_secs(30));
                let bytes = serde_json::to_vec(&serde_json::json!({
                    "assets": [{"name": "archive.tar.gz", "size": size}]
                }))?;
                output.write_all(&bytes)?;
                Ok(bytes.len() as u64)
            } else {
                assert_eq!(timeout, Duration::from_secs(seconds));
                Ok(size)
            }
        };
        assert!(source.fetch_uri_with(
            "https://github.com/gethamster/system/releases/download/v1/archive.tar.gz",
            2 * 1024 * 1024 * 1024,
            &mut Vec::new(),
            &mut runner,
        )?);
        assert_eq!(calls, 2);
    }
    assert_eq!(download_timeout(3300 * 1024 * 1024), MAX_DOWNLOAD_TIMEOUT);
    assert_eq!(download_timeout(u64::MAX), MAX_DOWNLOAD_TIMEOUT);
    Ok(())
}

#[test]
fn missing_track_asset_and_failed_authentication_remain_distinct() -> Result<()> {
    let source = GithubStorage::new("local", None)?;
    let mut calls = 0;
    let mut missing =
        |command: &mut Command, _: u64, _: Duration, output: &mut dyn Write| -> Result<u64> {
            arguments(command);
            calls += 1;
            output.write_all(b"[]")?;
            Ok(2)
        };
    assert!(!source.fetch_tracks_with(64, &mut Vec::new(), &mut missing)?);
    assert_eq!(calls, 1);
    let mut denied = |_: &mut Command, _: u64, _: Duration, _: &mut dyn Write| -> Result<u64> {
        anyhow::bail!("GitHub authentication unavailable")
    };
    assert!(
        source
            .fetch_tracks_with(64, &mut Vec::new(), &mut denied)
            .is_err()
    );
    Ok(())
}

#[test]
fn private_asset_metadata_rejects_missing_oversized_and_changed_downloads() -> Result<()> {
    let source = GithubStorage::new("local", None)?;
    let uri = "https://github.com/gethamster/oss-system/releases/download/v1/asset.json";
    for (metadata, payload, expected_calls, missing) in [
        (r#"{"assets":[]}"#, "", 1, true),
        (
            r#"{"assets":[{"name":"asset.json","size":65}]}"#,
            "",
            1,
            false,
        ),
        (
            r#"{"assets":[{"name":"asset.json","size":3}]}"#,
            "ab",
            2,
            false,
        ),
    ] {
        let mut calls = 0;
        let mut runner =
            |command: &mut Command, _: u64, _: Duration, output: &mut dyn Write| -> Result<u64> {
                arguments(command);
                let bytes = if calls == 0 {
                    metadata.as_bytes()
                } else {
                    payload.as_bytes()
                };
                calls += 1;
                output.write_all(bytes)?;
                Ok(bytes.len() as u64)
            };
        let result = source.fetch_uri_with(uri, 64, &mut Vec::new(), &mut runner);
        if missing {
            assert!(!result?);
        } else {
            assert!(result.is_err());
        }
        assert_eq!(calls, expected_calls);
    }
    Ok(())
}

#[test]
fn mirror_is_bounded_and_keeps_missing_distinct_from_errors() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    fs::create_dir(root.join("v1"))?;
    fs::write(root.join("v1/asset.tgz"), b"verified")?;
    let source = GithubStorage::new("local", Some(root.clone()))?;
    let uri = "https://github.com/gethamster/system/releases/download/v1/asset.tgz";
    let mut output = Vec::new();
    assert!(source.fetch_uri(uri, 8, &mut output)?);
    assert_eq!(output, b"verified");
    assert!(source.fetch_uri(uri, 7, &mut Vec::new()).is_err());
    assert!(!source.fetch_uri(&uri.replace("asset", "absent"), 8, &mut Vec::new())?);
    assert!(
        source
            .fetch_uri(&uri.replace("v1/", "../"), 8, &mut Vec::new())
            .is_err()
    );
    assert!(
        source
            .fetch_uri(
                &uri.replace("github.com", "evil.example"),
                8,
                &mut Vec::new()
            )
            .is_err()
    );
    assert!(source.fetch("bucket", "key", 8, &mut Vec::new()).is_err());
    assert!(source.report("bucket", "key", b"secret").is_err());
    Ok(())
}

#[test]
fn mirror_rejects_symlinked_content_and_invalid_configuration() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    fs::create_dir(root.join("v1"))?;
    fs::write(root.join("payload"), b"bytes")?;
    std::os::unix::fs::symlink(root.join("payload"), root.join("v1/asset.tgz"))?;
    let source = GithubStorage::new("standalone", Some(root.clone()))?;
    assert!(
        source
            .fetch_uri(
                "https://github.com/gethamster/system/releases/download/v1/asset.tgz",
                10,
                &mut Vec::new()
            )
            .is_err()
    );
    assert!(GithubStorage::new("../local", Some(root.clone())).is_err());
    let link = root.join("mirror-link");
    std::os::unix::fs::symlink(&root, &link)?;
    assert!(GithubStorage::new("local", Some(link)).is_err());
    Ok(())
}

#[test]
fn release_lookup_is_scope_bound_and_latest_is_validated() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let source = GithubStorage::new("standalone", Some(root.clone()))?;
    assert_eq!(
        source.immutable_manifest_uri("v1", "")?,
        "https://github.com/gethamster/system/releases/download/v1/system-update-standalone-darwin-arm64.json"
    );
    assert!(source.immutable_manifest_uri("../v1", "").is_err());
    fs::write(root.join("latest.json"), br#"{"release_id":"v1"}"#)?;
    assert_eq!(source.latest_release()?, "v1");
    assert_eq!(source.latest_legacy_release()?, "v1");
    fs::write(root.join("latest.json"), br#"{"release_id":"../v1"}"#)?;
    assert!(source.latest_release().is_err());
    Ok(())
}

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

#[test]
fn command_stream_has_byte_deadline_exit_and_writer_error_guards() -> Result<()> {
    let mut output = Vec::new();
    stream_command(
        &mut shell("printf abc"),
        3,
        Duration::from_secs(2),
        &mut output,
    )?;
    assert_eq!(output, b"abc");
    assert!(
        stream_command(
            &mut shell("printf abcd"),
            3,
            Duration::from_secs(2),
            &mut Vec::new()
        )
        .is_err()
    );
    assert!(
        stream_command(
            &mut shell("sleep 5"),
            3,
            Duration::from_millis(30),
            &mut Vec::new()
        )
        .is_err()
    );
    assert!(
        stream_command(
            &mut shell("exit 4"),
            3,
            Duration::from_secs(2),
            &mut Vec::new()
        )
        .is_err()
    );
    let started = Instant::now();
    assert!(
        stream_command(
            &mut shell("sleep 5 & exit 0"),
            3,
            Duration::from_millis(30),
            &mut Vec::new(),
        )
        .is_err()
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "orphaned output pipe must not hold cancellation"
    );
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("expected sink failure"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    assert!(
        stream_command(
            &mut shell("printf abc"),
            3,
            Duration::from_secs(2),
            &mut Broken
        )
        .is_err()
    );
    Ok(())
}

fn published(
    tag: &str,
    time: &str,
    asset: &str,
    draft: bool,
    prerelease: bool,
) -> serde_json::Value {
    serde_json::json!({"tag_name":tag,"published_at":time,"assets":[{"name":asset}],"draft":draft,"prerelease":prerelease})
}

#[test]
fn stable_discovery_is_platform_specific_and_excludes_baseline_and_drafts() -> Result<()> {
    let asset = "system-update-local-darwin-arm64.json";
    let releases = serde_json::json!([
        published(
            "v0.1.11",
            "2026-10-28T10:00:00Z",
            "system-linux.tar.gz",
            false,
            false
        ),
        published("baseline", "2026-10-28T11:00:00Z", asset, false, true),
        published("future", "2026-10-28T12:00:00Z", asset, true, false),
        published("mac-new", "2026-10-28T09:00:00Z", asset, false, false),
        published("mac-old", "2026-10-27T09:00:00Z", asset, false, false),
        published(
            "studio-new",
            "2026-10-28T13:00:00Z",
            "system-update-standalone-darwin-arm64.json",
            false,
            false
        )
    ]);
    let bytes = serde_json::to_vec(&releases)?;
    assert_eq!(
        select_stable_release("local", &bytes)?,
        Some("mac-new".into())
    );
    assert_eq!(
        select_stable_release("standalone", &bytes)?,
        Some("studio-new".into())
    );
    Ok(())
}

#[test]
fn stable_discovery_rejects_bad_eligible_identity_and_is_bounded() -> Result<()> {
    let asset = "system-update-local-darwin-arm64.json";
    assert_eq!(select_stable_release("local", b"[]")?, None);
    let malformed = serde_json::json!([published(
        "../bad",
        "2026-10-28T09:00:00Z",
        asset,
        false,
        false
    )]);
    assert!(select_stable_release("local", &serde_json::to_vec(&malformed)?).is_err());
    let malformed = serde_json::json!([published("v1", "not-a-time", asset, false, false)]);
    assert!(select_stable_release("local", &serde_json::to_vec(&malformed)?).is_err());
    let records = vec![published("v1", "2026-10-28T09:00:00Z", asset, false, false); 101];
    assert!(select_stable_release("local", &serde_json::to_vec(&records)?).is_err());
    assert!(select_stable_release("other", b"[]").is_err());
    let t = tempfile::tempdir()?;
    let source = GithubStorage::new("local", Some(t.path().canonicalize()?))?;
    assert_eq!(source.latest_portable_release()?, None);
    assert!(source.latest_release().is_err());
    Ok(())
}

#[test]
fn public_release_discovery_accepts_immutable_r2_and_github_assets() -> Result<()> {
    for prefix in [
        "https://dl.tryhamster.dev/releases/",
        "https://github.com/gethamster/oss-system/releases/download/",
        "https://github.com/gethamster/system/releases/download/",
        "gs://system-test-artifacts/releases/",
    ] {
        assert_eq!(
            public_release_tag(&format!("{prefix}v1/system-update-local-darwin-arm64.json"))?,
            "v1"
        );
    }
    for uri in [
        "https://dl.tryhamster.dev/channels/tracks.json",
        "https://dl.tryhamster.dev/releases/v1",
        "https://dl.tryhamster.dev/releases/v1/nested/manifest.json",
        "https://dl.tryhamster.dev/releases/../manifest.json",
        "https://dl.tryhamster.dev/releases/v1/manifest.json?token=private",
        "https://dl.tryhamster.dev.example.test/releases/v1/manifest.json",
        "gs://system-test-artifacts/channels/tracks.json",
        "gs://system-test-artifacts/releases/v1/nested/manifest.json",
        "gs://system-test-artifacts/releases/../manifest.json",
    ] {
        assert!(public_release_tag(uri).is_err(), "accepted {uri}");
    }
    assert_eq!(
        public_asset("gs://system-test-artifacts/releases/v1/catalog.json")?,
        "https://dl.tryhamster.dev/releases/v1/catalog.json"
    );
    Ok(())
}

#[test]
fn legacy_fallback_validates_one_immutable_tag() -> Result<()> {
    assert_eq!(legacy_tag(b"v0.1.11\n")?, "v0.1.11");
    for invalid in [
        b"../latest\n".as_slice(),
        b"v1\nv2\n",
        b" v1\n",
        b"",
        b"v1?token=private",
        b"\xff",
    ] {
        assert!(
            legacy_tag(invalid).is_err(),
            "invalid tag bytes must be rejected"
        );
    }
    assert!(legacy_tag(&vec![b'a'; METADATA_LIMIT as usize + 1]).is_err());
    Ok(())
}
