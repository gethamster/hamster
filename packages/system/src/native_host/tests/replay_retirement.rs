use super::*;
use crate::host_update::{Host, NativeHost};

fn replay_retirement_leftover(present: bool, stopped: bool) -> Result<()> {
    let _backend = mock::Guard::new();
    let (_temp, path, config) = host_fixture()?;
    lifecycle::bootstrap(&path)?;
    let previous: Value = serde_json::from_slice(&fs::read(&config.catalog_path)?)?;
    let mut next = previous.clone();
    next["profile"]["services"]
        .as_object_mut()
        .unwrap()
        .remove("admission");
    next["order"]
        .as_array_mut()
        .unwrap()
        .retain(|name| name != "admission");
    let candidate = config.release_dir.join("retirement-replay.json");
    config::private_json(&candidate, &next)?;
    let retired = std::collections::BTreeSet::from(["admission".to_owned()]);
    let selected = ["walgit".to_owned()];
    let host = NativeHost { config_path: path };
    host.transition(&candidate, &selected, &previous, &retired, false)?;
    assert_eq!(host.installed()?["order"], next["order"]);
    let filename = "system-native-admission.service";
    let unit = config
        .state_dir
        .parent()
        .unwrap()
        .join("units")
        .join(filename);
    assert!(!unit.exists());
    let owned = units::render(&config, &previous)?[filename].clone();
    // Model a leftover old definition after the destination catalog was persisted.
    if present {
        fs::write(&unit, &owned)?;
    }
    if stopped {
        mock::inactive(filename);
    }
    let before = mock::commands().len();
    let result = host.transition(&candidate, &selected, &previous, &retired, false);
    let calls = mock::commands();
    let replayed = &calls[before..];
    assert!(!replayed.contains(&vec!["stop".to_owned(), filename.to_owned()]));
    if stopped {
        result?;
        assert!(!unit.exists());
        assert_eq!(
            replayed.contains(&vec!["disable".to_owned(), filename.to_owned()]),
            present,
        );
        let service_events = replayed
            .iter()
            .filter(|call| matches!(call[0].as_str(), "stop" | "start"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            service_events,
            vec![
                vec!["stop".to_owned(), "system-native-walgit.service".to_owned()],
                vec![
                    "start".to_owned(),
                    "system-native-walgit.service".to_owned()
                ],
            ],
        );
    } else {
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&unit)?, owned);
        assert!(!replayed.contains(&vec!["disable".to_owned(), filename.to_owned()]));
        assert!(replayed.iter().all(|call| call[0] != "start"));
    }
    assert_eq!(host.installed()?["order"], next["order"]);
    Ok(())
}

#[test]
fn reliable_native_transition_replay_retired_owned_stopped_unit_is_cleaned_without_stop()
-> Result<()> {
    replay_retirement_leftover(true, true)
}

#[test]
fn reliable_native_transition_replay_retired_owned_live_unit_is_preserved_without_stop()
-> Result<()> {
    replay_retirement_leftover(true, false)
}

#[test]
fn reliable_native_transition_replay_retired_absent_stopped_unit_is_safe() -> Result<()> {
    replay_retirement_leftover(false, true)
}
