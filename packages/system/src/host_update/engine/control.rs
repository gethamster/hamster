use super::*;
impl Engine<'_> {
    fn pending_resume(&self) -> Result<Option<PendingResume>> {
        let pending = self.state.read::<PendingResume>("resume-pending.json")?;
        if let Some(pending) = &pending {
            ensure!(
                pending.schema_version == 1
                    && super::super::model::identifier(&pending.operation_id)
                    && pending.generation > 0,
                "invalid pending resume operation"
            );
        }
        Ok(pending)
    }
    pub(super) fn require_no_pending_resume(&self) -> Result<()> {
        ensure!(
            !self.state.path("resume-pending.json")?.exists(),
            "finish the pending resume operation before changing the installation"
        );
        Ok(())
    }
    pub fn poll(&self) -> Result<Value> {
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        let key = format!("control/runtime/{}/desired.json", self.config.tenant_id);
        let Some(desired) =
            source::json_object::<Desired>(self.source, &self.config.status_bucket, &key, 65536)?
        else {
            return Ok(json!({"status":"held","reason":"desired state unavailable"}));
        };
        desired.validate()?;
        if self.config.general_release_only {
            if let Ok(track) = desired.channel.parse() {
                self.require_track(track)?;
            }
            self.require_track(
                desired
                    .track
                    .unwrap_or(self.requested_track(&desired.channel)?),
            )?;
            self.require_track(self.requested_track(&desired.channel)?)?;
            ensure!(
                desired.channel != "candidate" && desired.pins.is_empty(),
                "operator policy forbids candidate channels and component overrides"
            );
        }
        ensure!(
            desired.channel != "candidate" || desired.track.is_some(),
            "the candidate channel requires a release track"
        );
        let acknowledged = self
            .state
            .read::<Acknowledgement>("acknowledged.json")?
            .unwrap_or_default();
        ensure!(
            desired.generation >= acknowledged.generation,
            "desired host generation cannot go backwards"
        );
        if let Some(maintenance) = &desired.maintenance {
            return self.maintenance(&desired, maintenance);
        }
        if self.state.path("quiesced.json")?.exists() || self.pending_resume()?.is_some() {
            return Ok(json!({"status":"quiesced","reason":"matching resume operation required"}));
        }
        if self.state.path("reader-journal.json")?.exists() {
            return Ok(
                json!({"status":"recovery_required","reason":"finish pending reader installation"}),
            );
        }
        if self.state.path("journal.json")?.exists() {
            self.settings_recovery()?;
            return Ok(json!({"status":"recovery_required"}));
        }
        if let Some(track) = desired.track.or_else(|| desired.channel.parse().ok())
            && (desired.generation > acknowledged.generation
                || self.state.selection()?.track.is_none())
        {
            self.select_track_locked(track)?;
        }
        if let Some(result) = self.settings_tick(&desired)? {
            if result["status"] == "ready" {
                self.acknowledge(&desired, desired.operation_id.clone())?;
            }
            return Ok(result);
        }
        if desired.paused {
            self.acknowledge(&desired, None)?;
            return Ok(json!({"status":"held","reason":"tenant updates paused"}));
        }
        let manifest = if desired.channel == "candidate" {
            super::super::model::channel_object(&self.config.update_manifest_uri, "candidate")?
        } else {
            self.config.update_manifest_uri.clone()
        };
        let outcome = self.apply_desired_locked(&desired, &manifest);
        match outcome {
            Ok(value) => {
                self.acknowledge(&desired, desired.operation_id.clone())?;
                Ok(value)
            }
            Err(error) => {
                let status = if self.state.path("journal.json")?.exists() {
                    "recovery_required"
                } else {
                    "held"
                };
                Ok(json!({"status":status,"reason":error.to_string()}))
            }
        }
    }
    pub(in crate::host_update) fn apply_desired_locked(
        &self,
        desired: &Desired,
        legacy_manifest: &str,
    ) -> Result<Value> {
        if let Some(outcome) = self.apply_track_locked(
            self.desired_track(desired)?,
            &desired.pins,
            desired.candidate_digest.as_deref(),
        )? {
            return Ok(outcome);
        }
        self.apply_locked(legacy_manifest, &Request::default(), &desired.pins)
    }
    fn acknowledge(&self, desired: &Desired, operation_id: Option<String>) -> Result<()> {
        self.state.write(
            "acknowledged.json",
            &Acknowledgement {
                generation: desired.generation,
                operation_id,
            },
        )
    }
    fn maintenance(&self, desired: &Desired, operation: &Maintenance) -> Result<Value> {
        ensure!(
            !self.state.path("journal.json")?.exists()
                && !self.state.path("reader-journal.json")?.exists(),
            "cannot replace VM during an unfinished application update"
        );
        let pending = self.pending_resume()?;
        if let Some(pending) = &pending {
            ensure!(
                operation.action == "resume"
                    && operation.operation_id == pending.operation_id
                    && desired.generation >= pending.generation,
                "resume request does not own the pending operation or generation"
            );
        }
        self.initialise()?;
        match operation.action.as_str() {
            "quiesce" => {
                if let Some(existing) = self.state.read::<Quiesced>("quiesced.json")? {
                    ensure!(
                        existing.operation_id == operation.operation_id,
                        "another replacement operation owns the tenant"
                    );
                }
                self.state.write(
                    "quiesced.json",
                    &Quiesced {
                        schema_version: 1,
                        operation_id: operation.operation_id.clone(),
                    },
                )?;
                self.host.quiesce()?;
                self.acknowledge(desired, Some(operation.operation_id.clone()))?;
                Ok(json!({"status":"quiesced","operation_id":operation.operation_id}))
            }
            "resume" => {
                let marker = self.state.read::<Quiesced>("quiesced.json")?;
                if let Some(marker) = &marker {
                    ensure!(
                        marker.schema_version == 1 && marker.operation_id == operation.operation_id,
                        "resume operation does not own tenant quiescence"
                    );
                }
                if marker.is_some() || pending.is_some() {
                    let current = self
                        .state
                        .selection()?
                        .current
                        .context("verified tenant selection missing")?;
                    self.verify_receipt(&current)?;
                    let path = stage::catalog(
                        self.source,
                        &self.state,
                        &current.catalog,
                        &current.artifacts,
                        &self.config.release_dir,
                    )?;
                    if pending.is_none() {
                        self.state.write(
                            "resume-pending.json",
                            &PendingResume {
                                schema_version: 1,
                                operation_id: operation.operation_id.clone(),
                                generation: desired.generation,
                            },
                        )?;
                    }
                    self.state.remove("quiesced.json")?;
                    let resumed = self.host.apply(&path, &[]).and_then(|health| {
                        ensure!(health["healthy"] == true, "resumed tenant failed readiness");
                        self.host.resume()
                    });
                    if let Err(error) = resumed {
                        self.state.write(
                            "quiesced.json",
                            &Quiesced {
                                schema_version: 1,
                                operation_id: operation.operation_id.clone(),
                            },
                        )?;
                        self.host.quiesce()?;
                        return Err(error);
                    }
                }
                let manifest = if desired.channel == "candidate" {
                    super::super::model::channel_object(
                        &self.config.update_manifest_uri,
                        "candidate",
                    )?
                } else {
                    self.config.update_manifest_uri.clone()
                };
                if !desired.paused
                    && let Err(error) = self.apply_desired_locked(desired, &manifest)
                {
                    self.state.write(
                        "quiesced.json",
                        &Quiesced {
                            schema_version: 1,
                            operation_id: operation.operation_id.clone(),
                        },
                    )?;
                    self.host.quiesce()?;
                    return Err(error);
                }
                ensure!(
                    self.host.health()?["healthy"] == true,
                    "resumed tenant is unhealthy"
                );
                self.acknowledge(desired, Some(operation.operation_id.clone()))?;
                self.state.remove("resume-pending.json")?;
                Ok(json!({"status":"ready","operation_id":operation.operation_id}))
            }
            _ => anyhow::bail!("unsupported host maintenance action"),
        }
    }
    pub fn observed(&self, status: &str, instance_id: &str, image: &str) -> Result<Value> {
        ensure!(
            [
                "ready",
                "updating",
                "held",
                "failed",
                "quiesced",
                "recovery_required"
            ]
            .contains(&status),
            "invalid runtime report status"
        );
        let valid_instance = if self.config.update_manifest_uri.starts_with("s3://") {
            instance_id.strip_prefix("i-").is_some_and(|id| {
                matches!(id.len(), 8 | 17) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        } else {
            !instance_id.is_empty()
                && instance_id.len() <= 128
                && instance_id.bytes().all(|byte| byte.is_ascii_digit())
        };
        ensure!(valid_instance, "invalid cloud instance identity");
        let selection = self.state.selection()?;
        let ack = self
            .state
            .read::<Acknowledgement>("acknowledged.json")?
            .unwrap_or_default();
        let mut health = selection
            .current
            .as_ref()
            .and_then(|c| c.catalog["profile"]["services"].as_object())
            .map(|services| {
                services
                    .keys()
                    .map(|name| (name.clone(), false))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();
        if let Ok(report) = self.host.health()
            && let Some(services) = report["services"].as_object()
        {
            for (name, value) in services {
                health.insert(name.clone(), value["healthy"] == true);
            }
        }
        let current = selection.current;
        let artifacts = current
            .as_ref()
            .map(|c| {
                c.artifacts
                    .iter()
                    .map(|(id, p)| (id.clone(), p.version.clone()))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();
        let quiesced = self.state.read::<Quiesced>("quiesced.json")?;
        let status = if status == "ready"
            && (health.is_empty() || health.values().any(|healthy| !*healthy))
        {
            "failed"
        } else {
            status
        };
        Ok(
            json!({"schema_version":1,"tenant_id":self.config.tenant_id,"installation_id":self.config.installation_id,"instance_id":instance_id,"applied_generation":ack.generation,"system_version":current.as_ref().map(|c|c.system_version.as_str()).unwrap_or(""),"catalog_sha256":current.as_ref().map(|c|c.catalog_sha256.as_str()).unwrap_or(""),"track":selection.track.unwrap_or_default(),"target":self.host.release_target(),"installed_track":current.as_ref().and_then(|c| c.track),"manifest_digest":current.as_ref().and_then(|c|c.manifest_digest.as_ref()),"feature_flags":current.as_ref().map(|c|c.feature_flags.clone()).unwrap_or_default(),"image":image,"artifacts":artifacts,"health":health,"status":status,"operation_id":ack.operation_id,"quiesced":quiesced.is_some()}),
        )
    }
}
