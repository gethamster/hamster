//! Release trust for user-owned native installations during signing-key rotation.
//!
//! The anchor file (`release-public-key.pem` beside the baseline catalog) is never
//! rewritten with new keys. Bootstrap CLIs installed before rotation compare it byte for
//! byte with their compiled key before they hand a command to the selected helper, so a
//! changed anchor refuses every `system` command on those installs. Added keys live in a
//! sibling extension file that newer readers use only after checking it still contains
//! every anchor key.
use super::{
    engine::Engine,
    portable::{private_read, write_private},
    verify::{first_trust_key, trusted_subset},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(super) const EXTENSION_FILE: &str = "release-trust-extension.pem";
const DIFFERS: &str = "native update trust anchor differs from this System release";

/// Choose this reader's trust for the installation and extend it to `authority` when safe.
///
/// The caller holds the maintenance lease. `selected_helper` reports whether the running
/// executable is the helper staged from the selection that verified with the current keys;
/// only then is `authority` (compiled into that helper) recorded as an extension. Without
/// that proof the installation keeps its current trust and the command continues.
pub(super) fn extend_trust_locked(
    engine: &mut Engine<'_>,
    authority: &str,
    selected_helper: impl FnOnce(&Path, &Value) -> Result<bool>,
) -> Result<()> {
    let anchor_path = engine.config.trusted_public_key.clone();
    let extension_path = anchor_path.with_file_name(EXTENSION_FILE);
    let mut anchor = String::from_utf8(private_read(&anchor_path)?)?;
    ensure!(
        anchor == engine.pem,
        "native update trust changed during verification"
    );
    let legacy = first_trust_key(authority)?;
    if anchor != legacy && trusted_subset(legacy, &anchor)? {
        // The first rotation reader wrote its bundle into the anchor itself. Restore the
        // anchor that bootstrap CLIs compare, and keep the bundle as the extension.
        ensure!(trusted_subset(&anchor, authority)?, DIFFERS);
        write_private(&extension_path, anchor.as_bytes())?;
        write_private(&anchor_path, legacy.as_bytes())?;
        anchor = legacy.to_owned();
    }
    let current = if extension_path.exists() {
        let extension = String::from_utf8(private_read(&extension_path)?)?;
        ensure!(
            trusted_subset(&anchor, &extension)?,
            "native update trust extension omits the installed trust anchor"
        );
        extension
    } else {
        anchor
    };
    engine.pem.clone_from(&current);
    if current == authority || trusted_subset(authority, &current)? {
        return Ok(());
    }
    ensure!(trusted_subset(&current, authority)?, DIFFERS);
    let selected = engine.controller_catalog_locked()?;
    if !selected_helper(&engine.config.state_dir, &selected)? {
        return Ok(());
    }
    write_private(&extension_path, authority.as_bytes())?;
    engine.pem = authority.to_owned();
    Ok(())
}

/// Whether this process runs the helper launcher staged from the verified `selected` catalog.
pub(super) fn running_selected_helper(state: &Path, selected: &Value) -> Result<bool> {
    let Some(launcher) = super::portable_launcher::stage_selected(state, selected)? else {
        return Ok(false);
    };
    let running = fs::read(std::env::current_exe()?)?;
    Ok(Sha256::digest(running) == Sha256::digest(fs::read(launcher)?))
}
