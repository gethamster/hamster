use super::*;
use crate::update_settings::{self as wire, Action, Schedule, Status};
fn desired(fixture: &Fixture) {
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(
            &json!({"schema_version":1,"generation":1,"channel":"stable","paused":false}),
        )
        .expect("desired"),
    );
}
fn queue(fixture: &Fixture, action: Action) -> Result<()> {
    fs::create_dir_all(fixture.config.state_dir.join("data"))?;
    let dir = wire::inbox(&fixture.config.state_dir)?;
    wire::write(
        &dir,
        "request.json",
        &wire::Request {
            id: uuid::Uuid::new_v4(),
            action,
        },
        true,
    )
}
fn status(fixture: &Fixture) -> Result<Status> {
    Ok(wire::read(&wire::inbox(&fixture.config.state_dir)?, "status.json")?.expect("status"))
}
#[test]
fn fresh_installation_polls_automatically_without_studio_inbox() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    fs::create_dir_all(fixture.config.state_dir.join("data"))?;
    assert!(!fixture.config.state_dir.join("data/system-update").exists());
    assert_eq!(fixture.engine().poll()?["status"], "ready");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    let published = status(&fixture)?;
    assert_eq!(published.phase, "ready");
    assert!(published.automatic_updates);
    assert_eq!(published.installed.as_ref().unwrap()["release_id"], "r2");
    Ok(())
}
#[test]
fn settings_checks_then_installs_exact_signed_selection_and_preserves_manual_policy() -> Result<()>
{
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    queue(
        &fixture,
        Action::Schedule {
            schedule: Schedule {
                enabled: false,
                minute_utc: 0,
            },
        },
    )?;
    fixture.engine().poll()?;
    queue(&fixture, Action::Check {})?;
    fixture.engine().poll()?;
    let checked = status(&fixture)?;
    assert_eq!(checked.phase, "checked");
    assert!(!checked.schedule.enabled);
    assert_eq!(
        checked.installed.as_ref().expect("installed")["release_id"],
        "r1"
    );
    let plan = checked.available.expect("available");
    assert_eq!(plan["versions"]["studio"], "r2");
    assert!(fixture.host.calls.borrow().is_empty());
    assert_eq!(fixture.engine().poll()?["status"], "held");
    queue(
        &fixture,
        Action::Install {
            release_id: "r2".into(),
            catalog_sha256: "0".repeat(64),
        },
    )?;
    fixture.engine().poll()?;
    assert_eq!(status(&fixture)?.phase, "failed");
    assert!(fixture.host.calls.borrow().is_empty());
    queue(
        &fixture,
        Action::Install {
            release_id: "r2".into(),
            catalog_sha256: plan["catalog_sha256"].as_str().expect("digest").into(),
        },
    )?;
    fixture.engine().poll()?;
    assert_eq!(status(&fixture)?.phase, "ready");
    assert_eq!(
        status(&fixture)?.installed.expect("installed")["release_id"],
        "r2"
    );
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["studio".to_owned()]]
    );
    Ok(())
}
#[test]
fn settings_handoff_needs_operator_opt_in_and_preserves_fleet_pause_and_health_rollback()
-> Result<()> {
    let mut fixture = Fixture::new();
    desired(&fixture);
    queue(&fixture, Action::Check {})?;
    fixture.engine().poll()?;
    assert!(
        wire::read::<Status>(&wire::inbox(&fixture.config.state_dir)?, "status.json")?.is_none()
    );
    // An unenabled handoff does not affect existing fleet reconciliation.
    assert_eq!(
        fixture
            .engine()
            .state
            .selection()?
            .current
            .expect("current")
            .release_id,
        "r2"
    );
    fixture.config.settings_updates_enabled = true;
    fixture.engine().rollback()?;
    fixture.engine().poll()?;
    let plan = status(&fixture)?.available.expect("available");
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(
            &json!({"schema_version":1,"generation":2,"channel":"stable","paused":true}),
        )
        .expect("desired"),
    );
    queue(
        &fixture,
        Action::Install {
            release_id: "r2".into(),
            catalog_sha256: plan["catalog_sha256"].as_str().expect("digest").into(),
        },
    )?;
    fixture.engine().poll()?;
    assert!(status(&fixture)?.error.expect("error").contains("paused"));
    desired(&fixture);
    fixture.host.fail.set(true);
    queue(
        &fixture,
        Action::Install {
            release_id: "r2".into(),
            catalog_sha256: plan["catalog_sha256"].as_str().expect("digest").into(),
        },
    )?;
    fixture.engine().poll()?;
    assert_eq!(status(&fixture)?.phase, "failed");
    assert_eq!(
        fixture
            .engine()
            .state
            .selection()?
            .current
            .expect("current")
            .release_id,
        "r1"
    );
    Ok(())
}
#[test]
fn nightly_uses_existing_poller_and_does_not_repeat_same_day() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    queue(
        &fixture,
        Action::Schedule {
            schedule: Schedule {
                enabled: true,
                minute_utc: 0,
            },
        },
    )?;
    fixture.engine().poll()?;
    assert!(fixture.host.calls.borrow().is_empty());
    assert_eq!(fixture.engine().poll()?["status"], "ready");
    fixture.engine().poll()?;
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    queue(
        &fixture,
        Action::Schedule {
            schedule: Schedule {
                enabled: false,
                minute_utc: 0,
            },
        },
    )?;
    fixture.engine().poll()?;
    assert!(!status(&fixture)?.schedule.enabled);
    Ok(())
}
#[test]
fn interrupted_settings_update_reports_recovery_and_never_replays_the_request() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    queue(&fixture, Action::Check {})?;
    fixture.engine().poll()?;
    let plan = status(&fixture)?.available.expect("available");
    queue(
        &fixture,
        Action::Install {
            release_id: "r2".into(),
            catalog_sha256: plan["catalog_sha256"].as_str().expect("digest").into(),
        },
    )?;
    fixture.host.interrupt.set(true);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fixture.engine().poll())).is_err()
    );
    assert_eq!(fixture.engine().poll()?["status"], "recovery_required");
    assert_eq!(status(&fixture)?.phase, "recovery_required");
    fixture.engine().rollback()?;
    fixture.engine().poll()?;
    assert_eq!(status(&fixture)?.phase, "failed");
    assert_eq!(
        fixture
            .engine()
            .state
            .selection()?
            .current
            .expect("current")
            .release_id,
        "r1"
    );
    assert!(
        wire::read::<wire::Request>(&wire::inbox(&fixture.config.state_dir)?, "request.json")?
            .is_none()
    );
    Ok(())
}
const WAIT: &str = "a wait that clears on its own";
const BLOCK: &str = "a block that needs action";
fn wait() -> Option<Hold> {
    Some(Hold::Wait(WAIT.into()))
}
fn block() -> Option<Hold> {
    Some(Hold::Block(BLOCK.into()))
}
fn manual(fixture: &Fixture) -> Result<Value> {
    queue(
        fixture,
        Action::Schedule {
            schedule: Schedule {
                enabled: false,
                minute_utc: 0,
            },
        },
    )?;
    fixture.engine().poll()?;
    queue(fixture, Action::Check {})?;
    fixture.engine().poll()?;
    Ok(status(fixture)?.available.expect("available"))
}
fn install(fixture: &Fixture, plan: &Value) -> Result<()> {
    queue(
        fixture,
        Action::Install {
            release_id: "r2".into(),
            catalog_sha256: plan["catalog_sha256"].as_str().expect("digest").into(),
        },
    )?;
    fixture.engine().poll()?;
    Ok(())
}
#[test]
fn a_wait_returns_a_manual_install_to_checked_with_its_reason() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    let plan = manual(&fixture)?;
    *fixture.host.hold.borrow_mut() = wait();
    install(&fixture, &plan)?;
    let waiting = status(&fixture)?;
    assert_eq!(waiting.phase, "checked");
    assert_eq!(waiting.error.as_deref(), Some(WAIT));
    assert_eq!(
        waiting.available,
        Some(plan.clone()),
        "Install stays offered"
    );
    assert!(fixture.host.calls.borrow().is_empty());
    *fixture.host.hold.borrow_mut() = None;
    install(&fixture, &plan)?;
    assert_eq!(status(&fixture)?.phase, "ready");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    Ok(())
}
#[test]
fn a_block_fails_a_manual_install_with_its_reason() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    let plan = manual(&fixture)?;
    *fixture.host.hold.borrow_mut() = block();
    install(&fixture, &plan)?;
    let blocked = status(&fixture)?;
    assert_eq!(blocked.phase, "failed");
    assert_eq!(blocked.error.as_deref(), Some(BLOCK));
    let error = fixture
        .engine()
        .apply(
            &fixture.config.update_manifest_uri,
            &Default::default(),
            &BTreeMap::new(),
        )
        .expect_err("a block refuses the update");
    assert_eq!(format!("{error:#}"), BLOCK);
    assert!(fixture.host.calls.borrow().is_empty());
    Ok(())
}
#[test]
fn a_wait_shows_the_automatic_update_as_checked_and_retries_on_the_next_poll() -> Result<()> {
    let mut fixture = Fixture::new();
    fixture.config.settings_updates_enabled = true;
    desired(&fixture);
    queue(&fixture, Action::Automatic {})?;
    fixture.engine().poll()?;
    assert_eq!(status(&fixture)?.phase, "saved");
    // As after an earlier poll that completed an update.
    let engine = fixture.engine();
    let mut settings = engine
        .state
        .read::<Value>("settings.json")?
        .expect("settings");
    settings["status"]["phase"] = json!("ready");
    engine.state.write("settings.json", &settings)?;
    let acknowledged = engine.state.read::<Value>("acknowledged.json")?;
    *fixture.host.hold.borrow_mut() = wait();
    assert_eq!(fixture.engine().poll()?["status"], "held");
    let waiting = status(&fixture)?;
    assert_eq!(waiting.phase, "checked", "not \"Update completed.\"");
    assert_eq!(waiting.error.as_deref(), Some(WAIT));
    assert_eq!(
        fixture.engine().state.read::<Value>("acknowledged.json")?,
        acknowledged,
        "a wait is not recorded as applied"
    );
    assert!(fixture.host.calls.borrow().is_empty());
    *fixture.host.hold.borrow_mut() = None;
    fixture.engine().poll()?;
    assert_eq!(status(&fixture)?.phase, "ready");
    assert_eq!(fixture.host.calls.borrow().len(), 1);
    Ok(())
}
#[test]
fn a_nightly_wait_retries_the_same_night_and_a_block_uses_it() -> Result<()> {
    for (hold, retried) in [(wait(), true), (block(), false)] {
        let mut fixture = Fixture::new();
        fixture.config.settings_updates_enabled = true;
        desired(&fixture);
        queue(
            &fixture,
            Action::Schedule {
                schedule: Schedule {
                    enabled: true,
                    minute_utc: 0,
                },
            },
        )?;
        fixture.engine().poll()?;
        *fixture.host.hold.borrow_mut() = hold;
        fixture.engine().poll()?;
        let held = status(&fixture)?;
        assert_eq!(held.phase, if retried { "checked" } else { "failed" });
        assert!(fixture.host.calls.borrow().is_empty());
        *fixture.host.hold.borrow_mut() = None;
        fixture.engine().poll()?;
        assert_eq!(fixture.host.calls.borrow().len(), usize::from(retried));
    }
    Ok(())
}
