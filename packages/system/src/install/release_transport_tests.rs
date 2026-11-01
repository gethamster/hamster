use super::*;
use sha2::{Digest, Sha256};

const URI: &str = "https://github.com/gethamster/oss-system/releases/download/v1/old.tar.gz";

#[test]
fn private_cross_release_asset_is_authenticated_and_checksum_verified() -> Result<()> {
    let cache = tempfile::tempdir()?;
    let downloads = tempfile::tempdir()?;
    let bytes = b"verified prior artifact";
    let manifest = json!({
        "assets":{"old.tar.gz":{"bytes":bytes.len(),"sha256":format!("{:x}",Sha256::digest(bytes))}},
        "assetSources":{"old.tar.gz":URI}
    });
    let result = cache_asset_with(
        &ReleaseSource::Github("v2".into()),
        "old.tar.gz",
        &manifest,
        cache.path(),
        downloads.path(),
        |uri, directory, asset, limit| {
            download_asset_with(
                uri,
                directory,
                asset,
                limit,
                |_, _, _, _| anyhow::bail!("private asset returns 404 anonymously"),
                |uri, limit, output| {
                    assert_eq!(uri, URI);
                    assert_eq!(limit, bytes.len() as u64);
                    output.write_all(bytes)?;
                    Ok(())
                },
            )
        },
    )?;
    assert_eq!(fs::read(result)?, bytes);
    Ok(())
}

#[test]
fn public_artifact_does_not_need_authenticated_transport() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = download_asset_with(
        URI,
        directory.path(),
        "old.tar.gz",
        4,
        |_, directory, asset, _| {
            let path = directory.join(asset);
            fs::write(&path, b"good")?;
            Ok(path)
        },
        |_, _, _| panic!("public download must not request credentials"),
    )?;
    assert_eq!(fs::read(path)?, b"good");
    Ok(())
}

#[test]
fn private_failure_never_persists_partial_artifact() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let result = download_asset_with(
        URI,
        directory.path(),
        "old.tar.gz",
        4,
        |_, _, _, _| anyhow::bail!("not public"),
        |_, _, output| {
            output.write_all(b"part")?;
            anyhow::bail!("authentication failed")
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read_dir(directory.path())?.count(), 0);
    Ok(())
}

#[test]
fn private_source_outside_system_never_receives_credentials() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let result = download_asset_with(
        "https://github.com/gethamster/other/releases/download/v1/archive.tar.gz",
        directory.path(),
        "archive.tar.gz",
        4,
        |_, _, _, _| anyhow::bail!("not public"),
        |_, _, _| panic!("foreign repository must not receive credentials"),
    );
    assert!(result.is_err());
    Ok(())
}

#[test]
fn private_download_still_rejects_wrong_digest_or_length() -> Result<()> {
    for content in [b"evil".as_slice(), b"bad".as_slice(), b"large".as_slice()] {
        let cache = tempfile::tempdir()?;
        let downloads = tempfile::tempdir()?;
        let manifest = json!({
            "assets":{"old.tar.gz":{"bytes":4,"sha256":format!("{:x}",Sha256::digest(b"good"))}},
            "assetSources":{"old.tar.gz":URI}
        });
        let result = cache_asset_with(
            &ReleaseSource::Github("v2".into()),
            "old.tar.gz",
            &manifest,
            cache.path(),
            downloads.path(),
            |uri, directory, asset, limit| {
                download_asset_with(
                    uri,
                    directory,
                    asset,
                    limit,
                    |_, _, _, _| anyhow::bail!("not public"),
                    |_, _, output| {
                        output.write_all(content)?;
                        Ok(())
                    },
                )
            },
        );
        assert!(result.is_err());
        assert!(!cache.path().join("old.tar.gz").exists());
    }
    Ok(())
}
