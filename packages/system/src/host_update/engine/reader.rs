//! Independent, signature-bound reader installation for existing native state.
use super::*;
use crate::{host_update::model::ArtifactPin, native_profile};
use semver::Version;

const RECORD: &str = "reader.json";
const JOURNAL: &str = "reader-journal.json";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reader {
    schema_version: u32,
    release_id: String,
    artifact: ArtifactPin,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReaderJournal {
    requested: Reader,
    previous: Option<Reader>,
}

// This signed legacy Linux artifact predates semantic helper pins. Its source
// Cargo.toml declares 0.1.2; recognize only the published immutable identity.
fn installed_version(pin: &ArtifactPin) -> Result<Version> {
    if pin.kind == super::super::model::ArtifactKind::Application
        && pin.version == "git-3db28864a579-99260de496f6"
        && pin.source_commit == "3db28864a5792178d5bbeb8c0684c8ee1bbeb7fa"
        && pin.sha256 == "99260de496f61cfd61f2e25181c4f874a090487d651b8f98808a4494d00f52fd"
        && pin.bytes == 8_361_100
    {
        return Ok(Version::new(0, 1, 2));
    }
    Version::parse(&pin.version).context("installed reader version must be semantic")
}

fn compatible_upgrade(next: &ArtifactPin, prior: &ArtifactPin) -> Result<bool> {
    let next_version = Version::parse(&next.version).context("reader version must be semantic")?;
    let prior_version = installed_version(prior)?;
    if next_version == prior_version {
        ensure!(
            next.kind == prior.kind
                && next.sha256 == prior.sha256
                && next.source_commit == prior.source_commit
                && next.bytes == prior.bytes,
            "reader version was reused for different content"
        );
    }
    Ok(next_version >= prior_version)
}

impl Engine<'_> {
    pub(super) fn verify_protected_reader(&self, selected: &Applied) -> Result<()> {
        if self.config.general_release_only
            && let Some(reader) = self.state.read::<Reader>(RECORD)?
        {
            let helper = selected
                .artifacts
                .get("system-helper")
                .context("qualified general-release helper is missing")?;
            ensure!(
                !compatible_upgrade(&reader.artifact, helper)? || helper == &reader.artifact,
                "protected host has an independent reader outside its qualified general-release; existing state is unchanged"
            );
        }
        Ok(())
    }

    fn verify_reader(&self, reader: &Reader) -> Result<Resolved> {
        ensure!(reader.schema_version == 1, "unsupported reader receipt");
        let resolved = self.resolve_release(&reader.release_id)?;
        ensure!(
            resolved.release.artifacts.get("system-helper") == Some(&reader.artifact),
            "reader receipt differs from its signed release"
        );
        ensure!(
            reader.artifact.kind == super::super::model::ArtifactKind::Application,
            "reader must be the signed System helper application"
        );
        // Earlier readers cannot preserve an independently installed reader anchor.
        ensure!(
            Version::parse(&reader.artifact.version)? >= Version::new(0, 1, 6),
            "selected reader predates independent reader installation"
        );
        Ok(resolved)
    }

    /// Preserve the newer independently installed reader across ordinary starts.
    /// The caller holds the maintenance lease through staging and registration.
    pub(in crate::host_update) fn controller_catalog_locked(&self) -> Result<Value> {
        if let Some(pending) = self.state.read::<ReaderJournal>(JOURNAL)? {
            ensure!(
                self.state.read::<Reader>(RECORD)?.as_ref() == Some(&pending.requested),
                "resume the pending reader installation before starting its controller"
            );
        }
        let selection = self.initialise()?;
        let selected = selection.current.context("installed release required")?;
        self.verify_receipt(&selected)?;
        let Some(reader) = self.state.read::<Reader>(RECORD)? else {
            return Ok(selected.catalog);
        };
        let resolved = self.verify_reader(&reader)?;
        let prior = selected
            .artifacts
            .get("system-helper")
            .context("installed helper missing")?;
        if compatible_upgrade(&reader.artifact, prior)? {
            Ok(resolved.catalog)
        } else {
            Ok(selected.catalog)
        }
    }

    #[cfg(test)]
    fn controller_catalog(&self) -> Result<Value> {
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.controller_catalog_locked()
    }

    /// Replace only the verified reader; service selection and policy stay intact.
    pub(in crate::host_update) fn install_reader(
        &self,
        release_id: &str,
        expected_source: Option<&str>,
    ) -> Result<Value> {
        self.require_unrestricted_update()?;
        let _lease = MaintenanceLease::acquire(&self.config.state_dir)?;
        self.require_no_pending_resume()?;
        ensure!(
            !self.state.path("journal.json")?.exists()
                && !self.state.path("quiesced.json")?.exists(),
            "finish existing application maintenance before installing a reader"
        );
        ensure!(
            self.state.selection()?.current.is_some(),
            "reader upgrade requires an adopted installation"
        );
        let selection = self.initialise()?;
        let resolved = self.resolve_release(release_id)?;
        let artifact = resolved
            .release
            .artifacts
            .get("system-helper")
            .context("release has no System reader")?
            .clone();
        ensure!(
            expected_source.is_none_or(|source| source == artifact.source_commit),
            "reader source differs from requested source"
        );
        let requested = Reader {
            schema_version: 1,
            release_id: release_id.into(),
            artifact,
        };
        self.verify_reader(&requested)?;
        let previous = self.state.read::<Reader>(RECORD)?;
        let selected = selection
            .current
            .as_ref()
            .and_then(|s| s.artifacts.get("system-helper"))
            .context("installed reader missing")?;
        let current = match &previous {
            Some(reader) => {
                self.verify_reader(reader)?;
                if compatible_upgrade(&reader.artifact, selected)? {
                    &reader.artifact
                } else {
                    selected
                }
            }
            None => selected,
        };
        ensure!(
            compatible_upgrade(&requested.artifact, current)?,
            "reader downgrade is not permitted"
        );
        let journal = match self.state.read::<ReaderJournal>(JOURNAL)? {
            Some(journal) => {
                ensure!(
                    journal.requested == requested,
                    "resume the pending reader installation"
                );
                ensure!(
                    previous == journal.previous || previous.as_ref() == Some(&requested),
                    "reader changed during recovery"
                );
                if let Some(prior) = &journal.previous {
                    self.verify_reader(prior)?;
                }
                journal
            }
            None => ReaderJournal {
                requested: requested.clone(),
                previous,
            },
        };
        self.state.write(JOURNAL, &journal)?;
        let archive = stage::acquire(
            self.source,
            &self.state,
            &requested.artifact.uri,
            &requested.artifact.sha256,
            requested.artifact.bytes,
            None,
        )?;
        let native: native_profile::Artifact = serde_json::from_value(
            resolved.catalog["profile"]["artifacts"]["system-helper"].clone(),
        )?;
        native_profile::prepare_artifact(&archive, &native, &self.config.state_dir)?;
        let launcher = super::super::portable_launcher::stage_selected(
            &self.config.state_dir,
            &resolved.catalog,
        )?
        .context("verified reader launcher missing")?;
        // Commit intent before activation: a restarted CLI must retain the new reader.
        self.state.write(RECORD, &requested)?;
        self.host
            .install_reader(&launcher, &requested.artifact.sha256)?;
        self.state.remove(JOURNAL)?;
        Ok(
            json!({"status":"reader-installed","reader_version":requested.artifact.version,
            "reader_source":requested.artifact.source_commit,"reader_sha256":requested.artifact.sha256,
            "launcher":launcher,"service_selection_changed":false}),
        )
    }

    pub(in crate::host_update) fn reader_references(&self) -> Result<Vec<(String, ArtifactPin)>> {
        let mut readers = self
            .state
            .read::<Reader>(RECORD)?
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(journal) = self.state.read::<ReaderJournal>(JOURNAL)? {
            readers.push(journal.requested);
            readers.extend(journal.previous);
        }
        for reader in &readers {
            self.verify_reader(reader)?;
        }
        Ok(readers
            .into_iter()
            .map(|r| (r.release_id, r.artifact))
            .collect())
    }

    pub(super) fn reader_may_change_to(&self, selected: Option<&ArtifactPin>) -> Result<bool> {
        let Some(reader) = self.state.read::<Reader>(RECORD)? else {
            return Ok(true);
        };
        self.verify_reader(&reader)?;
        let selected = selected.context("selected helper missing")?;
        Ok(!compatible_upgrade(&reader.artifact, selected)?)
    }

    pub(super) fn reader_status(&self) -> Result<Value> {
        let Some(reader) = self.state.read::<Reader>(RECORD)? else {
            return Ok(Value::Null);
        };
        self.verify_reader(&reader)?;
        Ok(
            json!({"version":reader.artifact.version,"source_commit":reader.artifact.source_commit,
            "sha256":reader.artifact.sha256,"release_id":reader.release_id,
            "activation_pending":self.state.path(JOURNAL)?.exists()}),
        )
    }
}

#[cfg(test)]
mod tests;
