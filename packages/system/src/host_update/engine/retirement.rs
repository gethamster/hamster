//! Explicit owner-authorized, digest-bound topology retirement.
use super::super::state::{Journal, Migration};
use super::*;
use std::collections::BTreeSet;

impl Engine<'_> {
    pub(in crate::host_update) fn retire_services(
        &self,
        preview: bool,
        retired: &BTreeSet<String>,
        expected: Option<&str>,
    ) -> Result<Value> {
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        if !self.state.path("journal.json")?.exists() {
            self.require_no_pending_resume()?;
        }
        ensure!(
            !self.state.path("reader-journal.json")?.exists(),
            "finish pending reader installation before service retirement"
        );
        ensure!(!retired.is_empty(), "explicit retirement set is required");
        ensure!(
            !self.state.path("quiesced.json")?.exists(),
            "installation is quiesced"
        );
        if let Some(journal) = self.state.read::<Journal>("journal.json")? {
            ensure!(!preview, "pending migration must be resumed or rolled back");
            let requested = Migration {
                manifest_digest: expected.context("expected digest required")?.into(),
                retired_services: retired.clone(),
            };
            ensure!(
                journal.migration.as_ref() == Some(&requested),
                "pending operation does not match retirement authorization"
            );
            self.verify_receipt(&journal.proposed)?;
            self.verify_receipt(
                journal
                    .before
                    .current
                    .as_ref()
                    .context("prior selection missing")?,
            )?;
            ensure!(
                journal.schema_version == 1
                    && journal.phase == "applying"
                    && journal.proposed.manifest_digest.as_deref()
                        == Some(requested.manifest_digest.as_str())
                    && journal
                        .track_observation
                        .as_ref()
                        .is_some_and(|o| o.digest == requested.manifest_digest),
                "pending migration snapshot is inconsistent"
            );
            let current = serde_json::to_value(self.state.selection()?)?;
            ensure!(
                current == serde_json::to_value(&journal.before)?
                    || current == serde_json::to_value(Self::committed_selection(&journal))?,
                "selection differs from pending migration"
            );
            return self.roll_forward(&journal);
        }
        let selection = self.initialise()?;
        let track = self.requested_track("")?;
        let (entry, verified) = self
            .track_manifest(track, None)?
            .context("selected track unavailable")?;
        self.check_track(
            &selection,
            track,
            &entry,
            &verified.release,
            &BTreeMap::new(),
        )?;
        let digest = entry.digest()?;
        ensure!(
            expected.is_none_or(|value| value == digest),
            "selected manifest differs from reviewed digest"
        );
        let cleanup_held = if preview {
            None
        } else {
            ensure!(
                expected == Some(digest.as_str()),
                "retirement requires reviewed manifest digest"
            );
            self.cleanup_candidates(&[&verified.release])
                .err()
                .map(|error| error.to_string())
        };
        let resolved = stage::materialize(self.source, &self.state, verified, &self.pem, None)?;
        let installed = self.host.installed()?;
        let planned = plan::build_with_retirement(
            &resolved.release,
            &resolved.catalog,
            &selection,
            &installed,
            &Request::default(),
            retired,
        )?;
        let old = selection
            .current
            .as_ref()
            .context("retirement requires an installed selection")?;
        ensure!(
            resolved.catalog["profile"]["services"]
                .as_object()
                .context("next services missing")?
                .keys()
                .all(|name| old.catalog["profile"]["services"].get(name).is_some()),
            "retirement cannot introduce unrelated services"
        );
        if preview {
            return Ok(
                json!({"track":track,"manifest_digest":digest,"retired_services":retired,
                "services":planned.services,"artifacts":planned.artifacts,"catalog_sha256":planned.catalog_sha256,
                "controller_changed":old.artifacts.get("system-helper") != resolved.release.artifacts.get("system-helper")}),
            );
        }
        self.state.remove("held-release.json")?;
        let mut outcome = self.apply_resolved_policy(
            resolved,
            &Request::default(),
            selection,
            Some((track, entry)),
            Some(Migration {
                manifest_digest: digest,
                retired_services: retired.clone(),
            }),
        )?;
        if outcome["cleanup_held"].is_null() {
            outcome["cleanup_held"] = serde_json::to_value(cleanup_held)?;
        }
        Ok(outcome)
    }
}
