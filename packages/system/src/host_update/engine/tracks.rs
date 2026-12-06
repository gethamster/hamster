//! One authenticated track entry selects the complete native installation.
use super::*;
use crate::release_tracks::{Manifest, Track, TrackRelease};
use sha2::{Digest, Sha256};

impl Engine<'_> {
    pub(in crate::host_update) fn require_track(&self, track: Track) -> Result<()> {
        ensure!(
            !self.config.general_release_only || track == Track::GeneralRelease,
            "operator policy permits only general-release"
        );
        Ok(())
    }

    pub(in crate::host_update) fn require_unrestricted_update(&self) -> Result<()> {
        ensure!(
            !self.config.general_release_only,
            "operator policy requires a complete signed general-release track update"
        );
        Ok(())
    }

    pub(in crate::host_update) fn maybe_plan_track(&self) -> Result<Option<Value>> {
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.plan_track_locked(self.requested_track("")?, &BTreeMap::new(), None)
    }
    pub(in crate::host_update) fn maybe_apply_track(&self) -> Result<Option<Value>> {
        self.require_track(self.requested_track("")?)?;
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.require_no_pending_resume()?;
        self.state.remove("held-release.json")?;
        self.apply_track_locked(self.requested_track("")?, &BTreeMap::new(), None)
    }
    pub fn select_track(&self, track: Track) -> Result<Value> {
        self.require_track(track)?;
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.require_no_pending_resume()?;
        self.select_track_locked(track)?;
        self.status()
    }

    pub(in crate::host_update) fn select_track_locked(&self, track: Track) -> Result<()> {
        self.require_track(track)?;
        let mut selection = self.initialise()?;
        selection.track = Some(track);
        self.state.write("selection.json", &selection)
    }

    pub(in crate::host_update) fn track_release(
        &self,
        track: Track,
        snapshot: Option<&str>,
    ) -> Result<Option<(TrackRelease, Resolved)>> {
        self.track_manifest(track, snapshot)?
            .map(|(entry, manifest)| {
                Ok((
                    entry,
                    stage::materialize(self.source, &self.state, manifest, &self.pem, None)?,
                ))
            })
            .transpose()
    }
    pub(super) fn track_manifest(
        &self,
        track: Track,
        snapshot: Option<&str>,
    ) -> Result<Option<(TrackRelease, stage::Verified)>> {
        self.require_track(track)?;
        let mut envelope = Vec::new();
        if let Some(digest) = snapshot {
            ensure!(
                super::super::model::hex(digest, 64),
                "invalid qualification snapshot digest"
            );
            if let Some(cached) = self.state.read::<Value>(&format!("track-{digest}.json"))? {
                envelope = serde_json::to_vec(&cached)?;
            } else {
                ensure!(
                    self.source.fetch_uri(
                        &super::super::model::release_object(
                            &self.config.update_manifest_uri,
                            &format!("tracks/{digest}.json")
                        )?,
                        super::super::model::MAX_MANIFEST_BYTES as u64,
                        &mut envelope
                    )?,
                    "qualification snapshot is unavailable"
                );
            }
        } else if !self.source.fetch_tracks(
            &self.config.update_manifest_uri,
            super::super::model::MAX_MANIFEST_BYTES as u64,
            &mut envelope,
        )? {
            return Ok(None);
        }
        let manifest = Manifest::parse(&super::super::verify::verify_active_payload(
            &envelope, &self.pem,
        )?)?;
        let target = self.host.release_target();
        let entry = match snapshot {
            Some(digest) => manifest.resolve_digest(digest, &target)?,
            None => manifest.resolve(track, &target)?,
        }
        .clone();
        ensure!(
            !self.config.general_release_only
                || entry.digest()? == manifest.resolve(Track::GeneralRelease, &target)?.digest()?,
            "requested digest is not the signed general-release entry"
        );
        ensure!(
            snapshot.is_none_or(|expected| entry.digest().is_ok_and(|actual| actual == expected)),
            "qualification snapshot digest mismatch"
        );
        let artifact = &entry.targets[&target].manifest;
        ensure!(
            artifact.bytes <= super::super::model::MAX_MANIFEST_BYTES as u64,
            "target manifest is too large"
        );
        let mut bytes = Vec::new();
        ensure!(
            self.source
                .fetch_uri(&artifact.uri, artifact.bytes, &mut bytes)?,
            "track target is unavailable"
        );
        ensure!(
            bytes.len() as u64 == artifact.bytes
                && format!("{:x}", Sha256::digest(&bytes)) == artifact.sha256,
            "track target manifest checksum or size mismatch"
        );
        super::super::verify::verify_active_envelope(&bytes, &self.pem)?;
        let verified = stage::verify_bytes(&artifact.uri, bytes, &self.pem)?;
        self.check_manifest_platform(&verified.release)?;
        entry.validate_native(&target, &verified.release)?;
        let digest = entry.digest()?;
        let value: Value = serde_json::from_slice(&envelope)?;
        self.state.write(&format!("track-{digest}.json"), &value)?;
        Ok(Some((entry, verified)))
    }

    pub(super) fn check_track(
        &self,
        selection: &Selection,
        track: Track,
        entry: &TrackRelease,
        release: &super::super::model::ReleaseManifest,
        pins: &BTreeMap<String, String>,
    ) -> Result<()> {
        ensure!(
            selection.pins.is_empty() && pins.is_empty(),
            "existing component pins require explicit migration before selecting a release track"
        );
        let digest = entry.digest()?;
        if let Some(seen) = selection.track_observations.get(&track) {
            ensure!(
                entry.generation >= seen.generation,
                "track generation cannot go backwards"
            );
            ensure!(
                entry.generation != seen.generation || seen.digest == digest,
                "track generation was reused for different content"
            );
        }
        if let Some(installed) = &selection.current {
            // Native generation remains an independent forward-only admission
            // condition. A newer publication does not authorize a downgrade.
            ensure!(
                release.generation >= installed.generation,
                "requested track is waiting for a compatible forward release"
            );
            let switching = installed.track.is_some_and(|current| current != track);
            for (name, artifact) in &release.artifacts {
                if let Some(prior) = installed.artifacts.get(name) {
                    if artifact.version == prior.version {
                        ensure!(
                            artifact.sha256 == prior.sha256
                                && artifact.source_commit == prior.source_commit,
                            "component version was reused for different content: {name}"
                        );
                    } else if let (Some(next), Some(old)) = (
                        numeric_version(&artifact.version),
                        numeric_version(&prior.version),
                    ) {
                        ensure!(
                            next >= old,
                            "requested track would downgrade component {name}"
                        );
                    } else {
                        // Commit-versioned components cannot be ordered here. Every track
                        // of a target shares one native generation sequence: points reach
                        // only developer-preview, each pin descends from the commit it
                        // replaces, and promotion copies those manifests. So a strictly
                        // newer generation carries every component at or after the
                        // installed one; an equal or older one proves nothing.
                        ensure!(
                            !switching || release.generation > installed.generation,
                            "requested track is waiting for provably forward component versions: {name}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    pub(in crate::host_update) fn plan_track_locked(
        &self,
        track: Track,
        pins: &BTreeMap<String, String>,
        snapshot: Option<&str>,
    ) -> Result<Option<Value>> {
        self.require_track(track)?;
        let selection = self.initialise()?;
        let Some((entry, resolved)) = self.track_release(track, snapshot)? else {
            ensure!(
                selection.track.is_none(),
                "selected track manifest is unavailable"
            );
            return Ok(None);
        };
        self.check_track(&selection, track, &entry, &resolved.release, pins)?;
        let planned = plan::build(
            &resolved.release,
            &resolved.catalog,
            &selection,
            &self.host.installed()?,
            &Request::default(),
        )?;
        let digest = entry.digest()?;
        let no_change = planned.no_change
            && selection.current.as_ref().is_some_and(|current| {
                current.track == Some(track)
                    && current.manifest_digest.as_deref() == Some(digest.as_str())
                    && current.feature_flags == entry.feature_flags
            });
        let held = if no_change {
            None
        } else {
            self.host
                .hold(&resolved.catalog, &planned.services)?
                .map(|hold| hold.to_string())
        };
        Ok(Some(
            json!({"track":track,"manifest_digest":digest,"feature_flags":entry.feature_flags,"release_id":planned.release_id,"catalog_sha256":planned.catalog_sha256,"versions":resolved.release.artifacts.iter().map(|(id,p)|(id,&p.version)).collect::<BTreeMap<_,_>>(),"artifacts":planned.artifacts,"services":planned.services,"retired_services":planned.retired,"no_change":no_change,"held":held}),
        ))
    }

    pub(in crate::host_update) fn apply_track_locked(
        &self,
        track: Track,
        pins: &BTreeMap<String, String>,
        snapshot: Option<&str>,
    ) -> Result<Option<Value>> {
        self.require_track(track)?;
        ensure!(
            !self.state.path("quiesced.json")?.exists(),
            "installation is quiesced for maintenance"
        );
        ensure!(
            !self.state.path("journal.json")?.exists(),
            "interrupted update requires explicit recovery"
        );
        let selection = self.initialise()?;
        let Some((entry, verified)) = self.track_manifest(track, snapshot)? else {
            ensure!(
                selection.track.is_none(),
                "selected track manifest is unavailable"
            );
            return Ok(None);
        };
        self.check_track(&selection, track, &entry, &verified.release, pins)?;
        ensure!(
            !self.state.path("reader-journal.json")?.exists(),
            "finish pending reader installation before application updates"
        );
        let cleanup_held = self
            .cleanup_candidates(&[&verified.release])
            .err()
            .map(|error| error.to_string());
        let resolved = stage::materialize(self.source, &self.state, verified, &self.pem, None)?;
        let digest = entry.digest()?;
        let flags = entry.feature_flags.clone();
        let mut outcome = self.apply_resolved_policy(
            resolved,
            &Request::default(),
            selection,
            Some((track, entry)),
            None,
        )?;
        if outcome["cleanup_held"].is_null() {
            outcome["cleanup_held"] = serde_json::to_value(cleanup_held)?;
        }
        let selection = self.state.selection()?;
        if let Err(error) = self.cleanup_track_records(&selection) {
            outcome["cleanup_held"] = error.to_string().into();
        }
        outcome["track"] = serde_json::to_value(track)?;
        outcome["manifest_digest"] = digest.into();
        outcome["feature_flags"] = serde_json::to_value(flags)?;
        Ok(Some(outcome))
    }

    pub(in crate::host_update) fn requested_track(&self, channel: &str) -> Result<Track> {
        Ok(self
            .state
            .selection()?
            .track
            .or_else(|| channel.parse().ok())
            .unwrap_or_else(|| {
                if channel == "candidate" {
                    Track::DeveloperPreview
                } else {
                    Track::GeneralRelease
                }
            }))
    }

    pub(in crate::host_update) fn desired_track(&self, desired: &Desired) -> Result<Track> {
        Ok(self
            .state
            .selection()?
            .track
            .or(desired.track)
            .unwrap_or(self.requested_track(&desired.channel)?))
    }

    pub(super) fn verify_track_receipt(
        &self,
        applied: &Applied,
        native: &super::super::model::ReleaseManifest,
    ) -> Result<()> {
        if self.config.general_release_only {
            ensure!(
                applied.track == Some(Track::GeneralRelease),
                "protected installation is not qualified for general-release"
            );
        }
        if applied.track.is_none() {
            ensure!(
                applied.manifest_digest.is_none() && applied.feature_flags.is_empty(),
                "unverified feature configuration in legacy receipt"
            );
            return Ok(());
        }
        let digest = applied
            .manifest_digest
            .as_deref()
            .context("track receipt digest missing")?;
        ensure!(
            super::super::model::hex(digest, 64),
            "invalid track receipt digest"
        );
        let envelope = self
            .state
            .read::<Value>(&format!("track-{digest}.json"))?
            .context("signed track receipt missing")?;
        let payload =
            super::super::verify::verify_payload(&serde_json::to_vec(&envelope)?, &self.pem)?;
        let manifest = Manifest::parse(&payload)?;
        let target = self.host.release_target();
        let entry = manifest.resolve_digest(digest, &target)?;
        ensure!(
            !self.config.general_release_only
                || entry.digest()? == manifest.resolve(Track::GeneralRelease, &target)?.digest()?,
            "installed digest is not the signed general-release entry"
        );
        ensure!(
            entry.digest()? == digest && entry.feature_flags == applied.feature_flags,
            "track receipt differs from signed feature configuration"
        );
        entry.validate_native(&target, native)
    }

    fn cleanup_track_records(&self, selection: &Selection) -> Result<()> {
        let mut keep = selection
            .track_observations
            .values()
            .map(|seen| seen.digest.clone())
            .collect::<std::collections::BTreeSet<_>>();
        for applied in [selection.current.as_ref(), selection.previous.as_ref()]
            .into_iter()
            .flatten()
        {
            keep.extend(applied.manifest_digest.iter().cloned());
        }
        if let Some(settings) = self.state.read::<Value>("settings.json")?
            && let Some(digest) = settings["status"]["available"]["manifest_digest"].as_str()
        {
            keep.insert(digest.into());
        }
        for item in fs::read_dir(&self.state.root)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(digest) = name
                .strip_prefix("track-")
                .and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            if super::super::model::hex(digest, 64) && !keep.contains(digest) {
                ensure!(item.file_type()?.is_file(), "unexpected track cache entry");
                self.state.remove(name)?;
            }
        }
        Ok(())
    }
}

fn numeric_version(version: &str) -> Option<semver::Version> {
    semver::Version::parse(version.strip_prefix('v').unwrap_or(version)).ok()
}
