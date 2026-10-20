use super::*;
use std::os::unix::fs::symlink;

fn record() -> Record {
    Record {
        version: 1,
        uid: 501,
        container_uuid: "11111111-1111-4111-8111-111111111111".into(),
        volume_uuid: Some("22222222-2222-4222-8222-222222222222".into()),
        label: "system-dev-501-33333333-3333-4333-8333-333333333333".into(),
        mountpoint: "/private/development/volume".into(),
        phase: "ready".into(),
    }
}
fn info_value() -> Value {
    let r = record();
    json!({"VolumeUUID":r.volume_uuid,"VolumeName":r.label,"FilesystemType":"apfs",
        "APFSContainerReference":"disk3","DeviceIdentifier":"disk3s9"})
}
#[test]
fn paths_reject_relative_traversal_symlinks_and_repository_state() {
    for path in [
        "relative",
        "/private/tmp/../state",
        "/private/tmp/a b",
        "/private//tmp/state",
        "/",
    ] {
        assert!(check_path(Path::new(path)).is_err(), "{path}");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("real")).unwrap();
    symlink(root.join("real"), root.join("link")).unwrap();
    assert!(check_path(&root.join("link/state")).is_err());
    fs::create_dir(root.join(".git")).unwrap();
    assert!(check_path(&root.join("state")).is_err());
}
#[test]
fn volume_identity_cannot_be_adopted_by_name_or_mountpoint_alone() {
    let value = info_value();
    let r = record();
    verify_volume(&value, &r, "disk3").unwrap();
    for (key, replacement) in [
        ("VolumeUUID", "44444444-4444-4444-8444-444444444444"),
        ("VolumeName", "other"),
        ("FilesystemType", "hfs"),
        ("APFSContainerReference", "disk4"),
        ("DeviceIdentifier", "disk3"),
    ] {
        let altered = json!({key:replacement});
        let mut changed = value.clone();
        changed[key] = altered[key].clone();
        assert!(verify_volume(&changed, &r, "disk3").is_err(), "{key}");
    }
}
#[test]
fn creation_requires_one_matching_volume_in_the_expected_container() {
    let r = record();
    let volume = json!({"Name":r.label,"APFSVolumeUUID":r.volume_uuid});
    let listing =
        |volumes| json!({"Containers":[{"ContainerReference":"disk3","Volumes":volumes}]});
    assert_eq!(
        created_uuid(&listing(json!([volume])), "disk3", &r.label).unwrap(),
        r.volume_uuid.unwrap()
    );
    assert!(created_uuid(&listing(json!([])), "disk3", &r.label).is_err());
    assert!(created_uuid(&listing(json!([volume.clone(), volume])), "disk3", &r.label).is_err());
    assert!(created_uuid(&listing(json!([])), "disk4", &r.label).is_err());
}
#[test]
fn fstab_append_preserves_existing_entries_and_is_idempotent() {
    let r = record();
    let original = "# private mappings\nUUID=other /other apfs rw 0 0";
    let updated = fstab_update(original, &r, "disk3s9").unwrap();
    assert!(updated.starts_with(original));
    assert!(updated.ends_with(" /private/development/volume apfs rw,nobrowse,owners 0 0\n"));
    assert_eq!(fstab_update(&updated, &r, "disk3s9").unwrap(), updated);
}
#[test]
fn fstab_rejects_uuid_label_device_and_equivalent_path_conflicts() {
    let r = record();
    for entry in [
        format!(
            "UUID={} /elsewhere apfs rw 0 0",
            r.volume_uuid.as_deref().unwrap()
        ),
        format!("LABEL={} /elsewhere apfs rw 0 0", r.label),
        "/dev/disk3s9 /elsewhere apfs rw 0 0".into(),
        "disk3s9 /elsewhere apfs rw 0 0".into(),
        "UUID=other /private/development/volume apfs rw 0 0".into(),
        "UUID=other /PRIVATE/development/./x/../volume apfs rw 0 0".into(),
        "UUID=other /private/development/volum\\145 apfs rw 0 0".into(),
    ] {
        assert!(fstab_update(&entry, &r, "disk3s9").is_err(), "{entry}");
    }
    let entry = fstab_update("", &r, "disk3s9").unwrap();
    assert!(fstab_update(&format!("{entry}{entry}"), &r, "disk3s9").is_err());
}
#[test]
fn state_lock_refuses_public_or_linked_directories() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let state = root.join("state");
    let guard = lock(&state, true).unwrap();
    assert!(lock(&state, false).is_err());
    drop(guard);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(lock(&state, false).is_err());
    symlink(&state, root.join("link")).unwrap();
    assert!(lock(&root.join("link"), false).is_err());
}
#[test]
fn records_are_private_and_fail_closed_after_interrupted_creation() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().canonicalize().unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let r = Record {
        uid: unsafe { libc::getuid() },
        mountpoint: state.join("volume"),
        label: format!(
            "system-dev-{}-33333333-3333-4333-8333-333333333333",
            unsafe { libc::getuid() }
        ),
        phase: "creating".into(),
        volume_uuid: None,
        ..record()
    };
    save(&state, &r, true).unwrap();
    assert_eq!(load(&state).unwrap(), r);
    assert!(save(&state, &r, true).is_err());
    assert!(recorded_info(&r).is_err());
    fs::remove_file(state.join("volume.json")).unwrap();
    fs::write(state.join("foreign"), serde_json::to_vec(&r).unwrap()).unwrap();
    symlink(state.join("foreign"), state.join("volume.json")).unwrap();
    assert!(load(&state).is_err());
}
#[test]
fn malformed_records_and_device_options_are_rejected() {
    assert!(!device("-plist", false));
    assert!(!device("disk3s9;whoami", true));
    assert!(!device("disk3s9", false));
    assert!(device("disk3s9", true));
    let r = Record {
        volume_uuid: None,
        ..record()
    };
    assert!(validate_record(&r).is_err());
    assert!(fstab_update("", &record(), "-help").is_err());
    let encoded = "UUID=other /private/\\777 apfs rw 0 0\n";
    assert!(
        fstab_update(encoded, &record(), "disk3s9")
            .unwrap()
            .starts_with(encoded)
    );
}
#[test]
fn regular_files_must_be_private_and_owned() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("record");
    fs::write(&path, "private").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    regular(&path, unsafe { libc::getuid() }).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(regular(&path, unsafe { libc::getuid() }).is_err());
}

#[test]
fn optimization_status_distinguishes_disabled_unknown_and_unmounted() {
    assert_eq!(
        spotlight_disabled("/volume:\n Indexing disabled.\n"),
        Some(true)
    );
    assert_eq!(
        spotlight_disabled("/volume:\n Indexing enabled.\n"),
        Some(false)
    );
    assert_eq!(spotlight_disabled("Error: unavailable"), None);
    let status = optimization_status(&record(), false);
    assert_eq!(status["noLogVerification"], "not-mounted");
    assert!(status["livePersistentFSEventsDisabled"].is_null());
    assert!(status["spotlightIndexingDisabled"].is_null());
}
