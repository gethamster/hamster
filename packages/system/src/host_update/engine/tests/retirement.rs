use super::*;
use std::collections::BTreeSet;
fn fixture() -> Fixture {
    let f = Fixture::new();
    rollback::rewrite_release(&f, "r2", |_, catalog, _| {
        catalog["profile"]["services"]
            .as_object_mut()
            .unwrap()
            .remove("studio");
        catalog["order"] = json!(["database"]);
    });
    tracks::publish(&f, "r2", 2, true);
    f
}
#[test]
fn retirement_requires_exact_operator_digest_and_never_applies_from_poll() -> Result<()> {
    let f = fixture();
    let engine = f.engine();
    assert_eq!(engine.poll()?["status"], "held");
    assert!(f.host.calls.borrow().is_empty());
    let obsolete = safety::obsolete_cache(&engine, 0)?;
    fs::write(&obsolete, b"review required control")?;
    let retired = BTreeSet::from(["studio".into()]);
    let plan = engine.retire_services(true, &retired, None)?;
    let digest = plan["manifest_digest"].as_str().unwrap();
    assert_eq!(fs::read(&obsolete)?, b"review required control");
    assert!(
        engine
            .retire_services(false, &retired, Some(&"0".repeat(64)))
            .is_err()
    );
    assert_eq!(fs::read(&obsolete)?, b"review required control");
    assert!(!engine.state.path("journal.json")?.exists());
    assert!(
        engine
            .retire_services(true, &BTreeSet::from(["database".into()]), None)
            .is_err()
    );
    assert!(f.host.calls.borrow().is_empty());
    engine.state.write("reader-journal.json", &json!({}))?;
    assert!(
        engine
            .retire_services(false, &retired, Some(digest))
            .is_err()
    );
    assert_eq!(fs::read(&obsolete)?, b"review required control");
    assert!(f.host.calls.borrow().is_empty());
    engine.state.remove("reader-journal.json")?;
    engine.retire_services(false, &retired, Some(digest))?;
    assert!(!obsolete.exists());
    assert!(
        f.host.catalog.borrow()["profile"]["services"]
            .get("studio")
            .is_none()
    );
    assert_eq!(engine.status()?["manifest_digest"], digest);
    assert_eq!(
        engine.status()?["feature_flags"]["studio.release-details"],
        true
    );
    Ok(())
}
#[test]
fn interrupted_retirement_retains_complete_track_snapshot_and_resumes_exact_operation() -> Result<()>
{
    let f = fixture();
    let engine = f.engine();
    let retired = BTreeSet::from(["studio".into()]);
    let plan = engine.retire_services(true, &retired, None)?;
    let digest = plan["manifest_digest"].as_str().unwrap();
    f.host.interrupt.set(true);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.retire_services(
            false,
            &retired,
            Some(digest)
        )))
        .is_err()
    );
    let journal = engine.state.read::<Journal>("journal.json")?.unwrap();
    assert_eq!(journal.proposed.manifest_digest.as_deref(), Some(digest));
    assert!(journal.proposed.feature_flags["studio.release-details"]);
    assert!(journal.track_observation.is_some());
    assert_eq!(engine.poll()?["status"], "recovery_required");
    assert!(
        engine
            .retire_services(false, &retired, Some(&"0".repeat(64)))
            .is_err()
    );
    engine.retire_services(false, &retired, Some(digest))?;
    assert!(!engine.state.path("journal.json")?.exists());
    assert_eq!(engine.status()?["manifest_digest"], digest);
    engine.rollback()?;
    assert!(
        f.host.catalog.borrow()["profile"]["services"]
            .get("studio")
            .is_some()
    );
    Ok(())
}
#[test]
fn ordinary_track_journal_binds_flags_before_host_mutation() -> Result<()> {
    let f = Fixture::new();
    tracks::publish(&f, "r2", 2, true);
    let engine = f.engine();
    f.host.interrupt.set(true);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.poll())).is_err());
    let journal = engine.state.read::<Journal>("journal.json")?.unwrap();
    assert!(journal.proposed.manifest_digest.is_some());
    assert!(journal.proposed.feature_flags["studio.release-details"]);
    Ok(())
}
fn dropped_composition_fixture(extra: &[&str]) -> Fixture {
    let f = Fixture::new();
    rollback::rewrite_release(&f, "r1", |_, catalog, _| {
        for name in ["runs", "horde"].iter().chain(extra) {
            catalog["profile"]["services"][*name] = json!({"artifact":"postgresql","arguments":[]});
        }
        catalog["order"] = json!(["database", "horde", "runs", "studio"]);
        *f.host.catalog.borrow_mut() = catalog.clone();
    });
    tracks::publish(&f, "r2", 2, true);
    f
}
#[test]
fn complete_track_update_retires_only_the_dropped_composition() -> Result<()> {
    let f = dropped_composition_fixture(&[]);
    let engine = f.engine();
    let plan = engine
        .plan_track_locked(
            crate::release_tracks::Track::GeneralRelease,
            &BTreeMap::new(),
            None,
        )?
        .unwrap();
    assert_eq!(plan["retired_services"], json!(["horde", "runs"]));
    engine.poll()?;
    let services = f.host.catalog.borrow()["profile"]["services"].clone();
    assert!(services.get("runs").is_none() && services.get("horde").is_none());
    assert!(!engine.state.path("journal.json")?.exists());
    engine.rollback()?;
    assert!(
        f.host.catalog.borrow()["profile"]["services"]
            .get("runs")
            .is_some()
    );

    let f = dropped_composition_fixture(&["unrelated"]);
    let engine = f.engine();
    assert_eq!(engine.poll()?["status"], "held");
    assert!(
        f.host.catalog.borrow()["profile"]["services"]
            .get("runs")
            .is_some()
    );
    Ok(())
}
