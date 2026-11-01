use super::*;
use serde_json::{Value, json};

fn manifest() -> Value {
    serde_json::from_slice(include_bytes!("../../../../distribution/tracks.json")).unwrap()
}

#[test]
fn initial_tracks_share_the_published_combination() -> Result<()> {
    let manifest = Manifest::parse(include_bytes!("../../../../distribution/tracks.json"))?;
    let digest = manifest.tracks[&Track::GeneralRelease].digest()?;
    for target in manifest.tracks[&Track::GeneralRelease].targets.keys() {
        for track in Track::ALL {
            assert_eq!(manifest.resolve(track, target)?.digest()?, digest);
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
