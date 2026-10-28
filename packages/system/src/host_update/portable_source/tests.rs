use super::*;
use std::io;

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
    let source = GithubStorage::new("foundry", Some(root.clone()))?;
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
    let source = GithubStorage::new("foundry", Some(root.clone()))?;
    assert_eq!(
        source.immutable_manifest_uri("v1")?,
        "https://github.com/gethamster/system/releases/download/v1/system-update-foundry-darwin-arm64.json"
    );
    assert!(source.immutable_manifest_uri("../v1").is_err());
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
            "foundry-new",
            "2026-10-28T13:00:00Z",
            "system-update-foundry-darwin-arm64.json",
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
        select_stable_release("foundry", &bytes)?,
        Some("foundry-new".into())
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
