use super::super::model::ReleaseManifest;
use super::*;
use sha2::{Digest, Sha256};
impl Engine<'_> {
    pub fn initialise(&self) -> Result<Selection> {
        let mut selection = self.state.selection()?;
        plan::validate_selection(&selection)?;
        if self.config.general_release_only {
            ensure!(
                selection.track == Some(crate::release_tracks::Track::GeneralRelease)
                    && selection
                        .current
                        .as_ref()
                        .is_some_and(|current| current.track
                            == Some(crate::release_tracks::Track::GeneralRelease)),
                "protected host requires an already qualified general-release installation; existing state is unchanged"
            );
        }
        if let Some(current) = &selection.current {
            self.verify_receipt(current)?;
            self.verify_protected_reader(current)?;
            return Ok(selection);
        }
        ensure!(
            !self.state.path("journal.json")?.exists(),
            "interrupted update requires recovery"
        );
        let baked = self.checked_platform(stage::baked(
            &self.state,
            &self.config.release_dir,
            &self.config.catalog_path,
            &self.pem,
        )?)?;
        let installed = self.host.installed()?;
        ensure!(
            installed["profile"]["artifacts"] == baked.catalog["profile"]["artifacts"],
            "installed artifacts differ from signed image; recovery held"
        );
        ensure!(
            self.host.health()?["healthy"] == true,
            "initial installation has not passed health verification"
        );
        let initial = plan::build(
            &baked.release,
            &baked.catalog,
            &selection,
            &installed,
            &Request::default(),
        )?;
        selection.highest_generation = baked.release.generation;
        selection.current = Some(plan::applied(&baked.release, &initial, &None, &installed));
        self.state.write("selection.json", &selection)?;
        Ok(selection)
    }
    pub(super) fn resolve_release(&self, id: &str) -> Result<Resolved> {
        if let Some(cached) = stage::active_cached_manifest(&self.state, id, &self.pem)? {
            return self.checked_platform(stage::materialize(
                self.source,
                &self.state,
                cached,
                &self.pem,
                Some(&self.config.catalog_path),
            )?);
        }
        let uri = self
            .source
            .immutable_manifest_uri(id, &self.config.update_manifest_uri)?;
        let value = stage::resolve(self.source, &self.state, &uri, &self.pem)?;
        ensure!(
            value.release.release_id == id,
            "immutable release object identity mismatch"
        );
        self.checked_platform(value)
    }

    /// Retained receipts cannot use archival keys to authenticate a new network manifest.
    fn resolve_retained_release(&self, id: &str) -> Result<Resolved> {
        if let Some(cached) = stage::cached(
            self.source,
            &self.state,
            id,
            &self.pem,
            &self.config.catalog_path,
        )? {
            return self.checked_platform(cached);
        }
        let baked = stage::baked(
            &self.state,
            &self.config.release_dir,
            &self.config.catalog_path,
            &self.pem,
        )?;
        ensure!(
            baked.release.release_id == id,
            "retained signed release is missing; historical network fallback is refused"
        );
        self.checked_platform(baked)
    }

    fn verify_active_sources(&self, applied: &Applied) -> Result<()> {
        let base = self.resolve_release(&applied.release_id)?;
        for (id, pin) in &applied.artifacts {
            if base.release.artifacts.get(id) == Some(pin) {
                continue;
            }
            let mut authenticated = false;
            for entry in fs::read_dir(&self.state.root)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if !name.starts_with("release-") || !name.ends_with(".json") {
                    continue;
                }
                let Some(value) = self.state.read::<Value>(name)? else {
                    continue;
                };
                if let Ok(release) = super::super::verify::verify_active_envelope(
                    &serde_json::to_vec(&value)?,
                    &self.pem,
                ) && release.artifacts.get(id) == Some(pin)
                {
                    authenticated = true;
                    break;
                }
            }
            ensure!(
                authenticated,
                "selected artifact has no active P384 provenance"
            );
        }
        Ok(())
    }
    pub(super) fn selected_release(
        &self,
        uri: &str,
        pins: &BTreeMap<String, String>,
        selection: &Selection,
    ) -> Result<Resolved> {
        let (base, pins) = self.selected_manifests(uri, pins, selection)?;
        self.materialize_selection(base, pins)
    }
    fn selected_manifests(
        &self,
        uri: &str,
        pins: &BTreeMap<String, String>,
        selection: &Selection,
    ) -> Result<(stage::Verified, BTreeMap<String, stage::Verified>)> {
        let base = stage::load(self.source, uri, &self.pem)?;
        self.check_manifest_platform(&base.release)?;
        let mut effective = pins.clone();
        effective.extend(selection.pins.clone());
        let mut verified = BTreeMap::new();
        for (id, release) in effective {
            ensure!(
                base.release.artifacts.contains_key(&id),
                "pinned component not in target release"
            );
            let manifest = match stage::active_cached_manifest(&self.state, &release, &self.pem)? {
                Some(manifest) => manifest,
                None => stage::load(
                    self.source,
                    &self
                        .source
                        .immutable_manifest_uri(&release, &self.config.update_manifest_uri)?,
                    &self.pem,
                )?,
            };
            ensure!(
                manifest.release.release_id == release,
                "immutable release object identity mismatch"
            );
            self.check_manifest_platform(&manifest.release)?;
            ensure!(
                manifest.release.artifacts.contains_key(&id),
                "pinned release omits selected artifact"
            );
            verified.insert(id, manifest);
        }
        Ok((base, verified))
    }
    pub(super) fn check_manifest_platform(&self, release: &ReleaseManifest) -> Result<()> {
        ensure!(
            release.platform == self.host.platform(),
            "signed release platform differs from this installation"
        );
        Ok(())
    }
    fn materialize_selection(
        &self,
        base: stage::Verified,
        pins: BTreeMap<String, stage::Verified>,
    ) -> Result<Resolved> {
        let base = stage::materialize(self.source, &self.state, base, &self.pem, None)?;
        let resolved = pins
            .into_iter()
            .map(|(id, manifest)| {
                Ok((
                    id,
                    stage::materialize(
                        self.source,
                        &self.state,
                        manifest,
                        &self.pem,
                        Some(&self.config.catalog_path),
                    )?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        super::super::compose::compose(base, &resolved)
    }
    pub fn plan(
        &self,
        uri: &str,
        request: &Request,
        pins: &BTreeMap<String, String>,
    ) -> Result<Value> {
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.plan_locked(uri, request, pins)
    }
    pub(in crate::host_update) fn plan_locked(
        &self,
        uri: &str,
        request: &Request,
        pins: &BTreeMap<String, String>,
    ) -> Result<Value> {
        self.require_unrestricted_update()?;
        let selection = self.initialise()?;
        let release = self.selected_release(uri, pins, &selection)?;
        let planned = plan::build(
            &release.release,
            &release.catalog,
            &selection,
            &self.host.installed()?,
            request,
        )?;
        let held = if planned.no_change {
            None
        } else {
            self.host
                .hold(&release.catalog, &planned.services)?
                .map(|hold| hold.to_string())
        };
        Ok(
            json!({"release_id":planned.release_id,"selected":planned.selected,"artifacts":planned.artifacts,"versions":release.release.artifacts.iter().map(|(id,p)|(id, &p.version)).collect::<BTreeMap<_,_>>(),"services":planned.services,"retired_services":planned.retired,"catalog_sha256":planned.catalog_sha256,"no_change":planned.no_change,"held":held}),
        )
    }
    pub fn apply(
        &self,
        uri: &str,
        request: &Request,
        pins: &BTreeMap<String, String>,
    ) -> Result<Value> {
        self.require_unrestricted_update()?;
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.require_no_pending_resume()?;
        self.state.remove("held-release.json")?;
        self.apply_locked(uri, request, pins)
    }
    pub(in crate::host_update) fn apply_locked(
        &self,
        uri: &str,
        request: &Request,
        pins: &BTreeMap<String, String>,
    ) -> Result<Value> {
        self.require_unrestricted_update()?;
        ensure!(
            !self.state.path("quiesced.json")?.exists(),
            "tenant is quiesced for image replacement"
        );
        ensure!(
            !self.state.path("journal.json")?.exists(),
            "interrupted update requires explicit rollback recovery"
        );
        let before = self.initialise()?;
        ensure!(
            !self.state.path("reader-journal.json")?.exists(),
            "finish pending reader installation before application updates"
        );
        let (base, pins) = self.selected_manifests(uri, pins, &before)?;
        let candidates = std::iter::once(&base.release)
            .chain(pins.values().map(|manifest| &manifest.release))
            .collect::<Vec<_>>();
        let cleanup_held = self
            .cleanup_candidates(&candidates)
            .err()
            .map(|error| error.to_string());
        let resolved = self.materialize_selection(base, pins)?;
        let mut outcome = self.apply_resolved_locked(resolved, request, before)?;
        if outcome["cleanup_held"].is_null() {
            outcome["cleanup_held"] = serde_json::to_value(cleanup_held)?;
        }
        Ok(outcome)
    }
    pub(super) fn apply_resolved_locked(
        &self,
        resolved: Resolved,
        request: &Request,
        before: Selection,
    ) -> Result<Value> {
        self.apply_resolved_policy(resolved, request, before, None, None)
    }
    pub(super) fn apply_resolved_policy(
        &self,
        resolved: Resolved,
        request: &Request,
        before: Selection,
        binding: Option<(
            crate::release_tracks::Track,
            crate::release_tracks::TrackRelease,
        )>,
        migration: Option<super::super::state::Migration>,
    ) -> Result<Value> {
        ensure!(
            !self.config.general_release_only
                || binding.as_ref().is_some_and(
                    |(track, _)| *track == crate::release_tracks::Track::GeneralRelease
                ),
            "operator policy requires a complete signed general-release track update"
        );
        ensure!(
            !self.state.path("reader-journal.json")?.exists(),
            "finish pending reader installation before application updates"
        );
        let installed = self.host.installed()?;
        let retired = migration
            .as_ref()
            .map(|m| m.retired_services.clone())
            .unwrap_or_default();
        let plan = plan::build_with_retirement(
            &resolved.release,
            &resolved.catalog,
            &before,
            &installed,
            request,
            &retired,
        )?;
        let mut proposed = plan::applied(&resolved.release, &plan, &before.current, &installed);
        let migration = match migration {
            None if !plan.retired.is_empty() => Some(super::super::state::Migration {
                manifest_digest: match &binding {
                    Some((_, entry)) => entry.digest()?,
                    None => proposed.catalog_sha256.clone(),
                },
                retired_services: plan.retired.clone(),
            }),
            migration => migration,
        };
        let track_observation = if let Some((track, entry)) = binding {
            let digest = entry.digest()?;
            proposed.track = Some(track);
            proposed.manifest_digest = Some(digest.clone());
            proposed.feature_flags = entry.feature_flags;
            Some(super::super::state::TrackObservation {
                generation: entry.generation,
                digest,
            })
        } else {
            None
        };
        if let Some(held) = self
            .state
            .read::<super::super::state::HeldRelease>("held-release.json")?
        {
            ensure!(
                held.catalog_sha256 != proposed.catalog_sha256,
                "this release failed previously; automatic retry is paused until a new selection or explicit apply"
            );
        }
        if plan.no_change {
            ensure!(
                self.host.health()?["healthy"] == true,
                "unchanged tenant is unhealthy"
            );
            let mut selected = Selection {
                current: Some(proposed),
                highest_generation: before.highest_generation.max(resolved.release.generation),
                ..before
            };
            Self::bind_observation(&mut selected, track_observation);
            self.state.write("selection.json", &selected)?;
            let cleanup_held = self.cleanup().err().map(|error| error.to_string());
            return Ok(
                json!({"status":"ready","changed":false,"release_id":resolved.release.release_id,"cleanup_held":cleanup_held}),
            );
        }
        self.admit(&resolved.catalog, &plan.services)?;
        self.verify_receipt(
            before
                .current
                .as_ref()
                .context("verified prior release missing")?,
        )?;
        self.settings_progress("downloading", &plan.services)?;
        let path = stage::catalog(
            self.source,
            &self.state,
            &proposed.catalog,
            &proposed.artifacts,
            &self.config.release_dir,
        )?;
        // A download can take minutes; a hold that began meanwhile still stops nothing.
        self.admit(&resolved.catalog, &plan.services)?;
        let journal = Journal {
            schema_version: 1,
            operation_id: uuid::Uuid::new_v4().to_string(),
            phase: "applying".into(),
            services: plan.services.clone(),
            before: before.clone(),
            proposed: proposed.clone(),
            migration,
            track_observation,
        };
        self.state.write("journal.json", &journal)?;
        self.finish_journal(&journal, &path)
    }
    /// Refuse to proceed while the host holds this update. A wait stays typed so
    /// Settings can tell it from a failure; a block keeps its plain reason.
    fn admit(&self, catalog: &Value, services: &[String]) -> Result<()> {
        match self.host.hold(catalog, services)? {
            None => Ok(()),
            Some(Hold::Block(reason)) => anyhow::bail!(reason),
            Some(wait) => Err(wait.into()),
        }
    }
    fn bind_observation(
        selection: &mut Selection,
        observation: Option<super::super::state::TrackObservation>,
    ) {
        if let Some(observation) = observation {
            let track = selection
                .current
                .as_ref()
                .and_then(|current| current.track)
                .expect("track observation has a verified track");
            selection.track = Some(track);
            selection.track_observations.insert(track, observation);
        }
    }
    pub(super) fn finish_journal(&self, journal: &Journal, path: &Path) -> Result<Value> {
        self.verify_active_sources(&journal.proposed)?;
        let prior = journal
            .before
            .current
            .as_ref()
            .context("prior selection missing")?;
        let retired = journal
            .migration
            .as_ref()
            .map(|m| m.retired_services.clone())
            .unwrap_or_default();
        let controller_changed = prior.artifacts.get("system-helper")
            != journal.proposed.artifacts.get("system-helper")
            && self.reader_may_change_to(journal.proposed.artifacts.get("system-helper"))?;
        self.settings_progress("restarting", &journal.services)?;
        let health = self
            .host
            .transition(
                path,
                &journal.services,
                &prior.catalog,
                &retired,
                controller_changed,
            )
            .and_then(|health| {
                self.settings_progress("verifying", &journal.services)?;
                ensure!(
                    health["healthy"] == true,
                    "updated services failed readiness"
                );
                let all = self.host.health()?;
                ensure!(
                    all["healthy"] == true,
                    "complete catalog failed post-update health"
                );
                Ok(all)
            });
        if let Err(error) = health {
            let recovery = self.restore(journal);
            if recovery.is_ok() {
                self.state.write(
                    "held-release.json",
                    &super::super::state::HeldRelease {
                        catalog_sha256: journal.proposed.catalog_sha256.clone(),
                    },
                )?;
                anyhow::bail!(
                    "update failed health verification; prior compatible release restored: {error:#}"
                )
            }
            anyhow::bail!(
                "update failed and rollback requires recovery; journal retained: {error:#}"
            );
        }
        let selected = Self::committed_selection(journal);
        self.state.write("selection.json", &selected)?;
        self.state.remove("journal.json")?;
        let cleanup_held = self.cleanup().err().map(|error| error.to_string());
        Ok(
            json!({"status":"ready","changed":true,"release_id":journal.proposed.release_id,
            "services":journal.services,"retired_services":retired,"cleanup_held":cleanup_held}),
        )
    }
    pub(super) fn roll_forward(&self, journal: &Journal) -> Result<Value> {
        let path = stage::catalog(
            self.source,
            &self.state,
            &journal.proposed.catalog,
            &journal.proposed.artifacts,
            &self.config.release_dir,
        )?;
        self.finish_journal(journal, &path)
    }
    pub(super) fn committed_selection(journal: &Journal) -> Selection {
        let mut selected = Selection {
            current: Some(journal.proposed.clone()),
            previous: journal.before.current.clone(),
            highest_generation: journal
                .before
                .highest_generation
                .max(journal.proposed.generation),
            ..journal.before.clone()
        };
        Self::bind_observation(&mut selected, journal.track_observation.clone());
        selected
    }
    pub(super) fn verify_receipt(&self, applied: &Applied) -> Result<()> {
        self.verified_receipt(applied).map(|_| ())
    }
    fn verified_receipt(&self, applied: &Applied) -> Result<ReleaseManifest> {
        let base = self.resolve_retained_release(&applied.release_id)?;
        let mut pins = BTreeMap::new();
        for (id, pin) in &applied.artifacts {
            if base.release.artifacts.get(id) == Some(pin) {
                continue;
            }
            let mut found = None;
            for entry in fs::read_dir(&self.state.root)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if !name.starts_with("release-") || !name.ends_with(".json") {
                    continue;
                }
                let Some(value) = self.state.read::<Value>(name)? else {
                    continue;
                };
                let bytes = serde_json::to_vec(&value)?;
                let verified = super::super::verify::verify_envelope(&bytes, &self.pem)?;
                if verified.artifacts.get(id) == Some(pin) {
                    found = Some(verified.release_id);
                    break;
                }
            }
            let release = found.context("receipt artifact has no signed provenance")?;
            pins.insert(id.clone(), self.resolve_retained_release(&release)?);
        }
        let reconstructed = super::super::compose::compose(base, &pins)?;
        ensure!(
            reconstructed.release.artifacts == applied.artifacts
                && reconstructed.catalog == applied.catalog,
            "private receipt differs from verified release catalogs"
        );
        let canonical = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&applied.catalog)?)
        );
        ensure!(
            applied.catalog_sha256 == reconstructed.release.catalog.sha256
                || applied.catalog_sha256 == canonical,
            "receipt catalog digest mismatch"
        );
        self.verify_track_receipt(applied, &reconstructed.release)?;
        Ok(reconstructed.release)
    }
    fn restore(&self, journal: &Journal) -> Result<Value> {
        ensure!(
            journal.schema_version == 1 && journal.proposed.backward_compatible,
            "rollback would cross an unsupported migration"
        );
        let old = journal
            .before
            .current
            .as_ref()
            .context("no prior verified release exists")?;
        self.verify_receipt(old)?;
        if journal.phase != "applying" {
            self.verify_active_sources(old)?;
        }
        // A partially applied key migration is durable too. Retain its recovery
        // journal instead of launching a prior gateway against the new key format.
        plan::admit_sandbox_key_migration(&self.host.installed()?, &old.catalog)?;
        let path = stage::catalog(
            self.source,
            &self.state,
            &old.catalog,
            &old.artifacts,
            &self.config.release_dir,
        )?;
        ensure!(
            self.host.transition(
                &path,
                &{
                    let mut services = journal.services.clone();
                    if let Some(migration) = &journal.migration {
                        services.extend(migration.retired_services.iter().cloned());
                        services.sort();
                        services.dedup();
                    }
                    services
                },
                &journal.proposed.catalog,
                &Default::default(),
                old.artifacts.get("system-helper")
                    != journal.proposed.artifacts.get("system-helper")
                    && self.reader_may_change_to(old.artifacts.get("system-helper"))?
            )?["healthy"]
                == true
                && self.host.health()?["healthy"] == true,
            "prior release failed rollback readiness"
        );
        self.state.write("selection.json", &journal.before)?;
        self.state.remove("journal.json")?;
        let cleanup_held = self.cleanup().err().map(|error| error.to_string());
        Ok(json!({"status":"ready","rolled_back_to":old.release_id,"cleanup_held":cleanup_held}))
    }
    pub fn rollback(&self) -> Result<Value> {
        if self.config.general_release_only {
            let selection = self.state.selection()?;
            if !self.state.path("journal.json")?.exists() {
                ensure!(
                    selection
                        .previous
                        .as_ref()
                        .is_some_and(|previous| previous.track
                            == Some(crate::release_tracks::Track::GeneralRelease)),
                    "operator policy forbids rollback outside qualified general-release"
                );
            }
        }
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        ensure!(
            !self.state.path("reader-journal.json")?.exists(),
            "finish pending reader installation before application rollback"
        );
        ensure!(
            !self.state.path("quiesced.json")?.exists(),
            "cannot roll back during image replacement"
        );
        if !self.state.path("journal.json")?.exists() {
            self.require_no_pending_resume()?;
        }
        if let Some(journal) = self.state.read::<Journal>("journal.json")? {
            // A crash after the selection commit leaves an applying journal for a release that already passed health.
            if journal.phase == "applying"
                && serde_json::to_value(self.state.selection()?)?
                    == serde_json::to_value(Self::committed_selection(&journal))?
            {
                self.verify_receipt(&journal.proposed)?;
                return self.roll_forward(&journal);
            }
            if journal.phase == "applying"
                && let Some(old) = &journal.before.current
                && plan::admit_sandbox_key_migration(&self.host.installed()?, &old.catalog).is_err()
            {
                self.verify_receipt(&journal.proposed)?;
                return self.roll_forward(&journal);
            }
            return self.restore(&journal);
        }
        let selected = self.initialise()?;
        let current = selected
            .current
            .as_ref()
            .context("current release missing")?;
        ensure!(
            current.backward_compatible,
            "current release does not permit compatible rollback"
        );
        let previous = selected
            .previous
            .as_ref()
            .context("no previous release available")?;
        let signed_current = self.verified_receipt(current)?;
        ensure!(
            signed_current.compatibility.backward_compatible,
            "signed current release does not permit compatible rollback"
        );
        let target = self.verified_receipt(previous)?;
        // Historical authentication does not authorize selecting an old signing authority.
        self.verify_active_sources(previous)?;
        let services =
            plan::rollback_services(current, previous, &target, &self.host.installed()?)?;
        if services.is_empty()
            && current.artifacts.get("system-helper") == previous.artifacts.get("system-helper")
        {
            ensure!(
                current.artifacts == previous.artifacts && current.catalog == previous.catalog,
                "rollback has binding changes without a restartable service; explicit reconciliation required"
            );
            ensure!(
                self.host.health()?["healthy"] == true,
                "unchanged rollback selection is unhealthy"
            );
            return Ok(
                json!({"status":"ready","changed":false,"retained_release_id":current.release_id}),
            );
        }
        self.state.write(
            "held-release.json",
            &super::super::state::HeldRelease {
                catalog_sha256: current.catalog_sha256.clone(),
            },
        )?;
        let before = Selection {
            current: Some(previous.clone()),
            previous: Some(current.clone()),
            highest_generation: selected.highest_generation.max(current.generation),
            ..selected.clone()
        };
        let journal = Journal {
            schema_version: 1,
            operation_id: uuid::Uuid::new_v4().to_string(),
            phase: "rolling_back".into(),
            services,
            before,
            proposed: current.clone(),
            migration: None,
            track_observation: None,
        };
        self.state.write("journal.json", &journal)?;
        self.restore(&journal)
    }
}
