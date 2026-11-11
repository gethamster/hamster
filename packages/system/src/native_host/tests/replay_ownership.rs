use super::*;
use crate::host_update::{Host, NativeHost};

#[test]
fn reliable_native_added_absent_inactive_unit_starts_without_stop() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let (prior, next, _, next_path) = added_replay_catalogs(&config, ["walgit", "replay-added"])?;
    config::private_json(&config.catalog_path, &prior)?;
    lifecycle::bootstrap(&path)?;
    let host = NativeHost { config_path: path };
    let unit_name = "system-native-replay-added.service";
    let unit = config
        .state_dir
        .parent()
        .unwrap()
        .join("units")
        .join(unit_name);
    assert_eq!(
        fs::symlink_metadata(&unit).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(!units::names(&host.installed()?)?.contains(&"replay-added".to_owned()));
    mock::inactive(unit_name);
    let before = mock::commands().len();

    host.transition(
        &next_path,
        &["replay-added".into(), "walgit".into()],
        &prior,
        &Default::default(),
        false,
    )?;

    let calls = mock::commands();
    let events = calls[before..]
        .iter()
        .filter(|call| matches!(call[0].as_str(), "stop" | "start"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        vec![
            vec!["stop".to_owned(), "system-native-walgit.service".to_owned()],
            vec![
                "start".to_owned(),
                "system-native-walgit.service".to_owned()
            ],
            vec!["start".to_owned(), unit_name.to_owned()],
        ]
    );
    assert!(
        calls[before..].iter().any(|call| {
            call[0] == "show" && call.get(1).map(String::as_str) == Some(unit_name)
        })
    );
    assert!(fs::symlink_metadata(&unit)?.is_file());
    assert_eq!(
        fs::read_to_string(&unit)?,
        units::render(&config, &next)?[unit_name]
    );
    assert_eq!(host.installed()?["order"], next["order"]);
    Ok(())
}

#[test]
fn reliable_native_added_unit_preflight_refuses_unowned_or_live_entries() -> Result<()> {
    for case in [
        "foreign-regular",
        "dangling-symlink",
        "absent-live",
        "owned-live",
    ] {
        let _backend = mock::Guard::new();
        let (_temp, path, config) = host_fixture()?;
        let (prior, next, _, next_path) =
            added_replay_catalogs(&config, ["walgit", "replay-added"])?;
        config::private_json(&config.catalog_path, &prior)?;
        lifecycle::bootstrap(&path)?;
        let host = NativeHost { config_path: path };
        let unit_name = "system-native-replay-added.service";
        let directory = config.state_dir.parent().unwrap().join("units");
        let unit = directory.join(unit_name);
        let missing_target = directory.join("missing-added-service-definition");
        assert!(!units::names(&host.installed()?)?.contains(&"replay-added".to_owned()));
        match case {
            "foreign-regular" => {
                fs::write(&unit, "[Service]\nExecStart=/foreign/operator-service\n")?;
                mock::inactive(unit_name);
            }
            "dangling-symlink" => {
                std::os::unix::fs::symlink(&missing_target, &unit)?;
                mock::inactive(unit_name);
            }
            "owned-live" => fs::write(&unit, &units::render(&config, &next)?[unit_name])?,
            "absent-live" => {}
            _ => unreachable!(),
        }
        let installed_path = config.state_dir.join("host-catalog.json");
        let installed_before = fs::read(&installed_path)?;
        let mut files_before = Vec::new();
        let mut entries_before = 0;
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            entries_before += 1;
            if entry.file_type()?.is_file() {
                files_before.push((entry.path(), fs::read(entry.path())?));
            }
        }
        let before = mock::commands().len();

        assert!(
            host.transition(
                &next_path,
                &["replay-added".into(), "walgit".into()],
                &prior,
                &Default::default(),
                false,
            )
            .is_err(),
            "{case}"
        );

        let calls = mock::commands();
        assert!(
            !calls[before..].iter().any(|call| {
                matches!(
                    call[0].as_str(),
                    "stop" | "start" | "disable" | "daemon-reload"
                )
            }),
            "{case}"
        );
        assert_eq!(fs::read(&installed_path)?, installed_before, "{case}");
        assert_eq!(fs::read_dir(&directory)?.count(), entries_before, "{case}");
        for (file, contents) in files_before {
            assert!(
                fs::symlink_metadata(&file)?.is_file(),
                "{case}: {}",
                file.display()
            );
            assert_eq!(fs::read(&file)?, contents, "{case}: {}", file.display());
        }
        match case {
            "dangling-symlink" => {
                assert!(fs::symlink_metadata(&unit)?.file_type().is_symlink());
                assert_eq!(fs::read_link(&unit)?, missing_target);
                assert!(!unit.exists());
            }
            "absent-live" => assert_eq!(
                fs::symlink_metadata(&unit).unwrap_err().kind(),
                std::io::ErrorKind::NotFound,
            ),
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn reliable_native_replay_refuses_unrelated_installed_order_with_matching_artifacts() -> Result<()>
{
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let (prior, next, _, next_path) = added_replay_catalogs(&config, ["walgit", "replay-added"])?;
    config::private_json(&config.catalog_path, &prior)?;
    lifecycle::bootstrap(&path)?;
    let host = NativeHost { config_path: path };
    let mut unrelated = host.installed()?;
    let order = unrelated["order"].as_array_mut().unwrap();
    let last = order.len() - 1;
    order.swap(last - 1, last);
    assert_eq!(
        unrelated["profile"]["artifacts"],
        prior["profile"]["artifacts"]
    );
    assert_eq!(
        unrelated["profile"]["artifacts"],
        next["profile"]["artifacts"]
    );
    assert_ne!(unrelated["order"], prior["order"]);
    assert_ne!(unrelated["order"], next["order"]);
    let installed_path = config.state_dir.join("host-catalog.json");
    config::private_json(&installed_path, &unrelated)?;
    let installed_before = fs::read(&installed_path)?;
    let directory = config.state_dir.parent().unwrap().join("units");
    let mut files_before = Vec::new();
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        files_before.push((entry.path(), fs::read(entry.path())?));
    }
    let unit = directory.join("system-native-replay-added.service");
    mock::inactive("system-native-replay-added.service");
    let before = mock::commands().len();

    assert!(
        host.transition(
            &next_path,
            &["replay-added".into(), "walgit".into()],
            &prior,
            &Default::default(),
            false,
        )
        .is_err()
    );

    let calls = mock::commands();
    assert!(!calls[before..].iter().any(|call| {
        matches!(
            call[0].as_str(),
            "stop" | "start" | "disable" | "daemon-reload"
        )
    }));
    assert_eq!(fs::read(&installed_path)?, installed_before);
    assert_eq!(fs::read_dir(&directory)?.count(), files_before.len());
    for (file, contents) in files_before {
        assert!(fs::symlink_metadata(&file)?.is_file());
        assert_eq!(fs::read(file)?, contents);
    }
    assert_eq!(
        fs::symlink_metadata(unit).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    Ok(())
}

#[test]
fn reliable_native_replay_refuses_missing_added_unit_after_interrupted_start() -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    let (prior, next, _, next_path) = added_replay_catalogs(&config, ["walgit", "replay-added"])?;
    config::private_json(&config.catalog_path, &prior)?;
    lifecycle::bootstrap(&path)?;
    let host = NativeHost { config_path: path };
    let unit_name = "system-native-replay-added.service";
    let directory = config.state_dir.parent().unwrap().join("units");
    let unit = directory.join(unit_name);
    let selected = ["replay-added".to_owned(), "walgit".to_owned()];
    mock::inactive(unit_name);
    mock::interrupt_after_start(unit_name);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            host.transition(&next_path, &selected, &prior, &Default::default(), false)
        }))
        .is_err()
    );
    assert_eq!(host.installed()?["order"], next["order"]);
    assert!(fs::symlink_metadata(&unit)?.is_file());
    assert_eq!(
        fs::read_to_string(&unit)?,
        units::render(&config, &next)?[unit_name]
    );
    fs::remove_file(&unit)?;
    let installed_path = config.state_dir.join("host-catalog.json");
    let installed_before = fs::read(&installed_path)?;
    let mut files_before = Vec::new();
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        files_before.push((entry.path(), fs::read(entry.path())?));
    }
    let before = mock::commands().len();

    assert!(
        host.transition(&next_path, &selected, &prior, &Default::default(), false,)
            .is_err()
    );

    let calls = mock::commands();
    assert!(!calls[before..].iter().any(|call| {
        matches!(
            call[0].as_str(),
            "stop" | "start" | "disable" | "daemon-reload"
        )
    }));
    assert_eq!(fs::read(&installed_path)?, installed_before);
    assert_eq!(fs::read_dir(&directory)?.count(), files_before.len());
    for (file, contents) in files_before {
        assert!(fs::symlink_metadata(&file)?.is_file());
        assert_eq!(fs::read(file)?, contents);
    }
    assert_eq!(
        fs::symlink_metadata(unit).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    Ok(())
}
