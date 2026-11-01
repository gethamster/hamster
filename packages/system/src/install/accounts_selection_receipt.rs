//! Noncredential installation binding, revalidated against live owning state on every use.
use super::super::{PreparedInstall, ProviderRecipe};
use crate::install::component_connections::files;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::PermissionsExt, path::Path};
const PATH: &str = "config/delivery-account-selection.json";

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    schema_version: u32,
    scope: String,
    account: String,
    owner: String,
    provider: String,
    auth_mode: String,
    base_url: String,
    model: String,
    packaged_model: String,
}
fn binding(p: &PreparedInstall, recipe: &ProviderRecipe, owner: &str, id: &str) -> Result<Binding> {
    Ok(Binding {
        schema_version: 1,
        scope: p.options.scope.clone(),
        account: id.into(),
        owner: owner.into(),
        provider: recipe.kind.into(),
        auth_mode: recipe.mode.into(),
        base_url: recipe.base_url.into(),
        model: recipe.model.clone(),
        packaged_model:
            p.manifest["applications"]["agent"][&p.options.scope]["execution"]["modelId"]
                .as_str()
                .context("Packaged model identity missing")?
                .into(),
    })
}
fn load(state: &Path) -> Result<Option<Binding>> {
    let path = crate::native_profile::paths::under(state, PATH)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
        Ok(_) => {
            let value = crate::component_catalog::wire::strict_json(&files::bytes(state, PATH)?)?;
            serde_json::from_value(value)
                .map(Some)
                .map_err(|_| anyhow::anyhow!("Invalid Delivery account selection receipt"))
        }
    }
}
pub(crate) fn resolve(
    p: &PreparedInstall,
    input: &BTreeMap<String, String>,
    recipe: &mut ProviderRecipe,
    owner: &str,
) -> Result<Option<String>> {
    let explicit = super::identifier(input.get("SYSTEM_DELIVERY_ACCOUNT_ID"), recipe)?;
    let Some(retained) = load(&p.options.state)? else {
        return Ok(explicit);
    };
    super::identifier(Some(&retained.account), recipe)?;
    ensure!(
        explicit.as_ref().is_none_or(|id| *id == retained.account),
        "Delivery account selection conflicts with its retained installation binding"
    );
    let execution = &p.manifest["applications"]["agent"][&p.options.scope]["execution"];
    let retained_recipe = ProviderRecipe::select(
        execution,
        &BTreeMap::from([("SYSTEM_DELIVERY_MODEL".into(), retained.model.clone())]),
    )?;
    let selected_recipe = if input.contains_key("SYSTEM_DELIVERY_MODEL") {
        &*recipe
    } else {
        &retained_recipe
    };
    ensure!(
        binding(p, selected_recipe, owner, &retained.account)? == retained,
        "Delivery account selection identity or exact model changed; preserve the original installation binding"
    );
    recipe.model = selected_recipe.model.clone();
    Ok(Some(retained.account))
}
pub(crate) fn retain(
    p: &PreparedInstall,
    recipe: &ProviderRecipe,
    owner: &str,
    id: &str,
) -> Result<()> {
    let expected = binding(p, recipe, owner, id)?;
    if let Some(existing) = load(&p.options.state)? {
        ensure!(
            existing == expected,
            "Delivery account selection changed during validation"
        );
        return Ok(());
    }
    checkpoint("before")?;
    publish(&p.options.state, &expected)?;
    checkpoint("after")
}
fn publish(state: &Path, expected: &Binding) -> Result<()> {
    let bytes = serde_json::to_vec(expected)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "Delivery account selection receipt exceeds size bound"
    );
    let path = crate::native_profile::paths::under(state, PATH)?;
    let parent = path.parent().context("Selection receipt parent missing")?;
    crate::native_profile::paths::private_directory(parent)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    stage.write_all(&bytes)?;
    stage.as_file().sync_all()?;
    // The first verified binding wins. A competing admission may reconcile the
    // exact same identity, but can never replace an already published binding.
    match stage.persist_noclobber(&path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(
                load(state)?.as_ref() == Some(expected),
                "Delivery account selection changed during publication"
            );
        }
        Err(_) => anyhow::bail!("Delivery account selection could not be retained"),
    }
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
#[cfg(not(test))]
fn checkpoint(_: &str) -> Result<()> {
    Ok(())
}
#[cfg(test)]
thread_local! { static FAIL: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
pub(crate) fn fail_at(phase: &'static str) {
    FAIL.with(|value| *value.borrow_mut() = Some(phase));
}
#[cfg(test)]
fn checkpoint(phase: &str) -> Result<()> {
    let fail = FAIL.with(|value| {
        if *value.borrow() == Some(phase) {
            value.borrow_mut().take();
            true
        } else {
            false
        }
    });
    ensure!(
        !fail,
        "Simulated selection receipt publication interruption"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn competing_first_publication_cannot_replace_an_existing_binding() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().canonicalize().unwrap();
        let first = Binding {
            schema_version: 1,
            scope: "standalone".into(),
            account: "first".into(),
            owner: "owner".into(),
            provider: "tuara".into(),
            auth_mode: "api".into(),
            base_url: "https://tuara.com/router/v1".into(),
            model: "google/gemini-4-argon".into(),
            packaged_model: "google/gemini-4-argon".into(),
        };
        let second = Binding {
            account: "second".into(),
            ..first.clone()
        };
        publish(&state, &first).unwrap();
        let original = fs::read(state.join(PATH)).unwrap();
        assert!(publish(&state, &second).is_err());
        assert_eq!(fs::read(state.join(PATH)).unwrap(), original);
        publish(&state, &first).unwrap();
        assert_eq!(fs::read(state.join(PATH)).unwrap(), original);
    }
}
