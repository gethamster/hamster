use super::*;

fn desired(fixture: &Fixture, generation: u64, action: &str, operation: &str) -> Result<()> {
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "generation": generation,
            "channel": "stable",
            "paused": true,
            "maintenance": {"operation_id": operation, "action": action}
        }))?,
    );
    Ok(())
}

fn pending(engine: &Engine<'_>, generation: u64) -> Result<()> {
    engine.state.write(
        "resume-pending.json",
        &json!({"schema_version": 1, "operation_id": "replacement", "generation": generation}),
    )
}

#[test]
fn reliable_native_resume_retries_after_abrupt_apply_exit_while_paused() -> Result<()> {
    let fixture = Fixture::new();
    desired(&fixture, 1, "quiesce", "replacement")?;
    fixture.engine().poll()?;
    let before = serde_json::to_value(fixture.engine().state.selection()?)?;
    desired(&fixture, 2, "resume", "replacement")?;
    fixture.host.interrupt.set(true);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { fixture.engine().poll() }))
            .is_err()
    );
    let engine = fixture.engine();
    assert!(!engine.state.path("quiesced.json")?.exists());
    eprintln!(
        "interrupted resume: pending={:?}, stopped={}, calls={:?}",
        engine.state.read::<Value>("resume-pending.json")?,
        fixture.host.stopped.get(),
        fixture.host.calls.borrow(),
    );
    assert_eq!(engine.poll()?["status"], "ready");
    assert!(!fixture.host.stopped.get());
    assert_eq!(serde_json::to_value(engine.state.selection()?)?, before);
    assert!(!engine.state.path("resume-pending.json")?.exists());
    assert_eq!(
        engine.state.read::<Value>("acknowledged.json")?.unwrap()["generation"],
        2
    );
    Ok(())
}

#[test]
fn reliable_native_resume_replays_durable_boundaries_even_after_ack() -> Result<()> {
    for (fenced, stopped, acknowledged) in [
        (true, true, false),
        (false, true, false),
        (false, false, false),
        (false, false, true),
    ] {
        let fixture = Fixture::new();
        desired(&fixture, 1, "quiesce", "replacement")?;
        fixture.engine().poll()?;
        let engine = fixture.engine();
        pending(&engine, 2)?;
        if !fenced {
            engine.state.remove("quiesced.json")?;
        }
        fixture.host.stopped.set(stopped);
        if acknowledged {
            engine.state.write(
                "acknowledged.json",
                &json!({
                    "generation": 2, "operation_id": "replacement"
                }),
            )?;
        }
        let selection = serde_json::to_value(engine.state.selection()?)?;
        desired(&fixture, 3, "resume", "replacement")?;
        let before = fixture.host.calls.borrow().len();
        assert_eq!(fixture.engine().poll()?["status"], "ready");
        eprintln!(
            "resume boundary fenced={fenced} stopped={stopped} acknowledged={acknowledged}: {:?}",
            &fixture.host.calls.borrow()[before..],
        );
        assert_eq!(fixture.host.calls.borrow().len(), before + 1);
        assert!(!fixture.host.stopped.get());
        assert!(!engine.state.path("quiesced.json")?.exists());
        assert!(!engine.state.path("resume-pending.json")?.exists());
        assert_eq!(serde_json::to_value(engine.state.selection()?)?, selection);
        assert_eq!(
            engine.state.read::<Value>("acknowledged.json")?.unwrap()["generation"],
            3
        );
    }
    Ok(())
}

#[test]
fn reliable_native_resume_rejects_owner_action_and_generation_mismatch() -> Result<()> {
    for (generation, action, operation) in [
        (2, "resume", "other"),
        (2, "quiesce", "replacement"),
        (1, "resume", "replacement"),
    ] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        engine.initialise()?;
        pending(&engine, 2)?;
        desired(&fixture, generation, action, operation)?;
        assert!(engine.poll().is_err());
        assert!(fixture.host.calls.borrow().is_empty());
        assert!(!fixture.host.stopped.get());
        assert!(!engine.state.path("quiesced.json")?.exists());
        assert_eq!(
            engine.state.read::<Value>("resume-pending.json")?.unwrap()["generation"],
            2
        );
        assert!(engine.state.read::<Value>("acknowledged.json")?.is_none());
    }
    Ok(())
}

#[test]
fn reliable_native_resume_pending_blocks_unowned_poll_and_direct_apply() -> Result<()> {
    for paused in [false, true] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        engine.initialise()?;
        pending(&engine, 2)?;
        fixture.source.objects.borrow_mut().insert(
            "control/runtime/tenant/desired.json".into(),
            serde_json::to_vec(&json!({
                "schema_version": 1, "generation": 3, "channel": "stable", "paused": paused
            }))?,
        );
        let before = serde_json::to_value(engine.state.selection()?)?;
        assert_ne!(engine.poll()?["status"], "ready");
        assert!(engine.state.read::<Value>("acknowledged.json")?.is_none());
        assert!(
            engine
                .apply(
                    &fixture.config.update_manifest_uri,
                    &Request::default(),
                    &BTreeMap::new(),
                )
                .is_err()
        );
        assert_eq!(serde_json::to_value(engine.state.selection()?)?, before);
        assert!(fixture.host.calls.borrow().is_empty());
        assert!(engine.state.path("resume-pending.json")?.exists());
    }
    Ok(())
}

#[test]
fn reliable_native_resume_pending_alone_preserves_explicit_journal_recovery() -> Result<()> {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine.initialise()?;
    fixture.host.interrupt.set(true);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            engine.apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new(),
            )
        }))
        .is_err()
    );
    assert!(engine.state.path("journal.json")?.exists());
    assert!(!engine.state.path("quiesced.json")?.exists());
    pending(&engine, 2)?;
    fixture.engine().rollback()?;
    assert!(!engine.state.path("journal.json")?.exists());
    assert!(engine.state.path("resume-pending.json")?.exists());
    assert_eq!(engine.state.selection()?.current.unwrap().release_id, "r1");
    Ok(())
}

struct ResumeFailureHost<'a> {
    host: &'a MockHost,
    ack_path: Option<PathBuf>,
    fail_final_health: bool,
}

impl Host for ResumeFailureHost<'_> {
    fn installed(&self) -> Result<Value> {
        self.host.installed()
    }
    fn health(&self) -> Result<Value> {
        if self.fail_final_health {
            Ok(json!({"healthy": false}))
        } else {
            self.host.health()
        }
    }
    fn apply(&self, path: &Path, services: &[String]) -> Result<Value> {
        self.host.apply(path, services)
    }
    fn quiesce(&self) -> Result<()> {
        self.host.quiesce()
    }
    fn resume(&self) -> Result<Value> {
        let health = self.host.resume()?;
        if let Some(path) = &self.ack_path {
            fs::remove_file(path)?;
            fs::create_dir(path)?;
        }
        Ok(health)
    }
}

#[test]
fn reliable_native_resume_later_errors_retain_pending_without_new_fence() -> Result<()> {
    for fail_ack in [false, true] {
        let fixture = Fixture::new();
        desired(&fixture, 1, "quiesce", "replacement")?;
        fixture.engine().poll()?;
        let original = fixture.engine();
        pending(&original, 2)?;
        original.state.remove("quiesced.json")?;
        let host = ResumeFailureHost {
            host: &fixture.host,
            ack_path: if fail_ack {
                Some(original.state.path("acknowledged.json")?)
            } else {
                None
            },
            fail_final_health: !fail_ack,
        };
        desired(&fixture, 2, "resume", "replacement")?;
        let engine = Engine::new(&fixture.config, &fixture.source, &host)?;
        assert!(engine.poll().is_err());
        assert!(engine.state.path("resume-pending.json")?.exists());
        assert!(!engine.state.path("quiesced.json")?.exists());
        assert!(!fixture.host.stopped.get());
        if !fail_ack {
            assert_eq!(
                engine.state.read::<Value>("acknowledged.json")?.unwrap()["generation"],
                1
            );
        }
    }
    Ok(())
}

#[test]
fn reliable_native_resume_rejects_invalid_intent_and_unsigned_receipt() -> Result<()> {
    for intent in [
        json!({"schema_version": 2, "operation_id": "replacement", "generation": 2}),
        json!({"schema_version": 1, "operation_id": "../other", "generation": 2}),
        json!({"schema_version": 1, "operation_id": "replacement", "generation": 0}),
    ] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        engine.initialise()?;
        engine.state.write("resume-pending.json", &intent)?;
        desired(&fixture, 2, "resume", "replacement")?;
        assert!(engine.poll().is_err());
        assert!(fixture.host.calls.borrow().is_empty());
        assert!(engine.state.read::<Value>("acknowledged.json")?.is_none());
    }
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine.initialise()?;
    pending(&engine, 2)?;
    let mut selection = engine.state.selection()?;
    selection.current.as_mut().unwrap().catalog["profile"]["services"]["unverified"] =
        json!({"artifact": "studio", "arguments": []});
    engine.state.write("selection.json", &selection)?;
    desired(&fixture, 2, "resume", "replacement")?;
    assert!(engine.poll().is_err());
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(engine.state.path("resume-pending.json")?.exists());
    assert!(engine.state.read::<Value>("acknowledged.json")?.is_none());
    Ok(())
}

#[test]
fn reliable_native_resume_keeps_reader_and_application_journal_exclusion() -> Result<()> {
    for journal in ["journal.json", "reader-journal.json"] {
        let fixture = Fixture::new();
        let engine = fixture.engine();
        engine.initialise()?;
        pending(&engine, 2)?;
        engine.state.write(journal, &json!({}))?;
        desired(&fixture, 2, "resume", "replacement")?;
        assert!(engine.poll().is_err());
        assert!(fixture.host.calls.borrow().is_empty());
        assert!(engine.state.path("resume-pending.json")?.exists());
        assert!(engine.state.read::<Value>("acknowledged.json")?.is_none());
    }
    Ok(())
}
