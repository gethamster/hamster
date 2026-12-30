use super::*;
use serde_json::{Value, json};

fn manifest() -> Value {
    let bytes = resolve_source(
        include_bytes!("../../../../distribution/tracks.example.json"),
        |name| {
            Some(
                match name {
                    "SYSTEM_ARTIFACT_BUCKET" => "system-test-system-artifacts",
                    "SYSTEM_PROJECT_ID" => "system-test",
                    "SYSTEM_INSTANCE_ID" => "test-instance",
                    _ => return None,
                }
                .into(),
            )
        },
    )
    .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn committed_tracks_resolve_their_published_targets() -> Result<()> {
    let manifest = Manifest::parse(&serde_json::to_vec(&manifest())?)?;
    for track in Track::ALL {
        let entry = &manifest.tracks[&track];
        for target in entry.targets.keys() {
            assert_eq!(manifest.resolve(track, target)?.digest()?, entry.digest()?);
        }
    }
    assert!(
        manifest
            .resolve(Track::GeneralRelease, "not-published")
            .is_err()
    );
    Ok(())
}

#[test]
fn public_track_artifacts_require_immutable_release_paths() {
    let artifact = |uri: &str| Artifact {
        uri: uri.into(),
        sha256: "a".repeat(64),
        bytes: 1,
    };
    for uri in [
        "https://dl.tryhamster.dev/releases/build/catalog.json",
        "https://dl.tryhamster.dev/components/scope/artifact",
    ] {
        assert!(artifact(uri).validate().is_ok(), "{uri}");
    }
    for uri in [
        "https://dl.tryhamster.dev/channels/tracks.json",
        "https://dl.tryhamster.dev/keys/release-public-key.pem",
        "https://dl.tryhamster.dev/releases/../channels/tracks.json",
        "https://dl.tryhamster.dev/releases/object?version=1",
        "https://other.example/releases/object",
    ] {
        assert!(artifact(uri).validate().is_err(), "{uri}");
    }
}

#[test]
fn aws_artifacts_require_release_keys_and_digest_pinned_registry_hosts() {
    let digest = "a".repeat(64);
    let artifact = |uri: String| Artifact {
        uri,
        sha256: digest.clone(),
        bytes: 1,
    };
    assert!(
        artifact("s3://test-artifacts/releases/r1/manifest.json".into())
            .validate()
            .is_ok()
    );
    assert!(
        artifact("s3://test-artifacts/channels/current.json".into())
            .validate()
            .is_err()
    );
    let host = "123456789012.dkr.ecr.us-west-2.amazonaws.com";
    let image = |host: &str| artifact(format!("oci://{host}/test/agent@sha256:{digest}"));
    assert!(image(host).validate().is_ok());
    assert!(image(&format!("{host}.example")).validate().is_err());
    assert!(image(&format!("{host}:8080")).validate().is_err());
    assert!(
        image("invalid.dkr.ecr.us-west-2.amazonaws.com")
            .validate()
            .is_err()
    );
}

#[test]
fn unrelated_track_changes_do_not_change_qualification_identity() -> Result<()> {
    let mut value = manifest();
    let original = Manifest::parse(&serde_json::to_vec(&value)?)?;
    value["tracks"]["developer-preview"]["generation"] = json!(99);
    value["tracks"]["developer-preview"]["feature_flags"]["studio.release-details"] = json!(true);
    let changed = Manifest::parse(&serde_json::to_vec(&value)?)?;
    assert_eq!(
        original.tracks[&Track::GeneralRelease].digest()?,
        changed.tracks[&Track::GeneralRelease].digest()?
    );
    assert_ne!(
        original.tracks[&Track::DeveloperPreview].digest()?,
        changed.tracks[&Track::DeveloperPreview].digest()?
    );
    Ok(())
}

#[test]
fn manifest_rejects_missing_targets_duplicate_keys_and_untrusted_artifacts() -> Result<()> {
    let initial = manifest();
    let target = initial["tracks"]["general-release"]["targets"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    for value in [
        {
            let mut v = initial.clone();
            v["schema_version"] = json!(2);
            v
        },
        {
            let mut v = initial.clone();
            v["tracks"].as_object_mut().unwrap().remove("early-release");
            v
        },
        {
            let mut v = initial.clone();
            v["tracks"]["general-release"]["targets"][target.as_str()]["components"] =
                json!(["absent"]);
            v
        },
        {
            let mut v = initial.clone();
            v["tracks"]["general-release"]["feature_flags"]["unqualified"] = json!(true);
            v
        },
        {
            let mut v = initial.clone();
            v["tracks"]["general-release"]["components"]["agent"]["artifacts"][target.as_str()]["uri"] =
                json!("http://example.com/artifact");
            v
        },
    ] {
        assert!(Manifest::parse(&serde_json::to_vec(&value)?).is_err());
    }
    let duplicate = serde_json::to_string(&initial)?.replace(
        "\"studio.release-details\":false",
        "\"studio.release-details\":false,\"studio.release-details\":true",
    );
    assert!(Manifest::parse(duplicate.as_bytes()).is_err());
    Ok(())
}

#[test]
fn unknown_features_are_disabled_even_if_present_in_manifest() -> Result<()> {
    let mut value = manifest();
    value["tracks"]["developer-preview"]["feature_flags"]["unknown.flag"] = json!(true);
    value["tracks"]["developer-preview"]["feature_flags"]["studio.release-details"] = json!(true);
    let manifest = Manifest::parse(&serde_json::to_vec(&value)?)?;
    let release = &manifest.tracks[&Track::DeveloperPreview];
    assert!(!release.feature_enabled("unknown.flag", &["studio.release-details"]));
    assert!(release.feature_enabled("studio.release-details", &["studio.release-details"]));
    Ok(())
}

#[test]
fn entry_digest_is_canonical_across_json_key_order() -> Result<()> {
    let value = manifest();
    let first = Manifest::parse(&serde_json::to_vec(&value)?)?;
    let pretty = Manifest::parse(&serde_json::to_vec_pretty(&value)?)?;
    assert_eq!(
        first.tracks[&Track::GeneralRelease].digest()?,
        pretty.tracks[&Track::GeneralRelease].digest()?
    );
    let bytes = serde_json::to_vec(&value["tracks"]["general-release"])?;
    assert_eq!(
        first.tracks[&Track::GeneralRelease].digest()?,
        format!("{:x}", Sha256::digest(bytes))
    );
    Ok(())
}

#[test]
fn source_variables_are_explicit_and_cannot_inject_json() -> Result<()> {
    assert_eq!(
        resolve_source(br#""${SYSTEM_INSTANCE_ID}""#, |_| Some(
            "test-instance".into()
        ))?,
        br#""test-instance""#
    );
    assert!(resolve_source(br#""${OTHER_VALUE}""#, |_| Some("value".into())).is_err());
    assert!(resolve_source(br#""${SYSTEM_INSTANCE_ID}""#, |_| None).is_err());
    assert!(resolve_source(br#""${SYSTEM_INSTANCE_ID}""#, |_| Some("bad\"value".into())).is_err());
    assert!(
        resolve_source(br#""${SYSTEM_ARTIFACT_BUCKET}""#, |_| Some(
            "../bucket".into()
        ))
        .is_err()
    );
    assert_eq!(resolve_source(b"{}", |_| None)?, b"{}");
    Ok(())
}

#[test]
fn a_linux_point_preserves_the_mac_revision() -> Result<()> {
    let mut source = manifest();
    let studio = &mut source["tracks"]["developer-preview"]["components"]["studio"];
    let original = studio["source_commit"].as_str().unwrap().to_owned();
    let next = "b".repeat(40);
    studio["target_revisions"] = json!({
        "local-linux-x86_64": {"version": "next", "source_commit": next}
    });
    let parsed = Manifest::parse(&serde_json::to_vec(&source)?)?;
    let preview = &parsed.tracks[&Track::DeveloperPreview];
    let studio = &preview.components["studio"];
    assert_eq!(
        studio.revision_for("local-linux-x86_64"),
        ("next", next.as_str())
    );
    assert_eq!(studio.revision_for("local-darwin-arm64").1, original);
    source["tracks"]["developer-preview"]["components"]["studio"]["target_revisions"]["absent"] =
        json!({"version": "next", "source_commit": next});
    assert!(Manifest::parse(&serde_json::to_vec(&source)?).is_err());
    Ok(())
}

#[test]
fn older_and_newer_shaped_catalogs_both_parse() -> Result<()> {
    // Older shape: no per-target revisions anywhere.
    let mut older = manifest();
    for release in older["tracks"].as_object_mut().unwrap().values_mut() {
        for component in release["components"].as_object_mut().unwrap().values_mut() {
            component
                .as_object_mut()
                .unwrap()
                .remove("target_revisions");
        }
    }
    Manifest::parse(&serde_json::to_vec(&older)?)?;
    // Newer shape: fields this CLI has never heard of, at every level.
    let mut newer = manifest();
    newer["catalog_note"] = json!("a field from a later release");
    for release in newer["tracks"].as_object_mut().unwrap().values_mut() {
        release["rollout"] = json!({"percent": 50});
        for component in release["components"].as_object_mut().unwrap().values_mut() {
            component["provenance"] = json!({"builder": "mac"});
            for artifact in component["artifacts"].as_object_mut().unwrap().values_mut() {
                artifact["signature_uri"] = json!("https://example.com/sig");
            }
        }
        for target in release["targets"].as_object_mut().unwrap().values_mut() {
            target["platform_note"] = json!("new");
        }
    }
    Manifest::parse(&serde_json::to_vec(&newer)?)?;
    Ok(())
}

#[test]
fn a_catalog_that_needs_a_newer_cli_says_how_to_update() -> Result<()> {
    let mut value = manifest();
    value["minimum_cli"] = json!("99.0.0");
    let error = Manifest::parse(&serde_json::to_vec(&value)?)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("needs system CLI 99.0.0 or later"),
        "{error}"
    );
    assert!(error.contains(UPDATE_CLI), "{error}");
    value["minimum_cli"] = json!(env!("CARGO_PKG_VERSION"));
    Manifest::parse(&serde_json::to_vec(&value)?)?;
    value["minimum_cli"] = json!("0.0.1-rc.1");
    Manifest::parse(&serde_json::to_vec(&value)?)?;
    Ok(())
}

#[test]
fn an_unreadable_catalog_names_the_cli_and_the_update_command() {
    let error = format!(
        "{:#}",
        Manifest::parse(br#"{"schema_version": "one"}"#).unwrap_err()
    );
    assert!(error.contains("cannot read the release catalog"), "{error}");
    assert!(error.contains(UPDATE_CLI), "{error}");
}

#[test]
fn a_signed_catalog_is_named_instead_of_asking_for_a_newer_cli() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("tracks.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "key_id": "system-releases-v1",
            "payload": "e30=",
            "signature": "c2lnbmF0dXJl"
        }))?,
    )?;
    let path = path.to_string_lossy().into_owned();
    let error = format!("{:#}", run(&["show".into(), path]).unwrap_err());
    assert!(
        error.contains("is a signed release catalog. `system tracks` reads the manifest inside it: base64-decode the file's `payload` field and pass that file instead."),
        "{error}"
    );
    assert!(!error.contains(UPDATE_CLI), "{error}");
    for unreadable in [&b""[..], &br#"{"schema_version": "one"}"#[..]] {
        let other = directory.path().join("other.json");
        std::fs::write(&other, unreadable)?;
        let other = other.to_string_lossy().into_owned();
        let error = format!("{:#}", run(&["show".into(), other]).unwrap_err());
        assert!(error.contains(UPDATE_CLI), "{error}");
    }
    Ok(())
}
