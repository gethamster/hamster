//! The private application owner applies one checked backend connection.
use super::*;

/// Read the installation-owned Studio view without exposing a general runtime writer.
pub(in crate::install) fn component_environment(state: &Path) -> Result<(String, Environment)> {
    let runtime: Runtime = serde_json::from_value(
        crate::install::component_connections::files::read(state, "apps/runtime.json")?,
    )
    .map_err(|_| anyhow::anyhow!("installed application configuration unavailable"))?;
    ensure!(
        runtime.studio_env.get("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID")
            == Some(&runtime.organization_id),
        "installed organization binding differs"
    );
    studio_project_bindings(&runtime.studio_env)?;
    Ok((runtime.organization_id, runtime.studio_env))
}

pub(in crate::install) fn component_binding(
    studio: &Environment,
    project: &str,
    binding: &Value,
) -> Result<Environment> {
    let mut entries = studio_project_bindings(studio)?;
    ensure!(
        binding["organizationId"].as_str()
            == studio
                .get("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID")
                .map(String::as_str),
        "component organization differs"
    );
    if let Some(existing) = entries.get(project) {
        ensure!(
            existing == binding,
            "component Studio connection already has a different binding"
        );
    } else {
        entries.insert(project.into(), binding.clone());
    }
    let mut result = studio.clone();
    result.insert(
        "FOUNDRY_BACKEND_CREDENTIALS_JSON".into(),
        serde_json::to_string(&entries)?,
    );
    Ok(result)
}

/// Add one checked component connection; preserve native owners and their private state.
pub(in crate::install) fn enroll_component(
    state: &Path,
    project: &str,
    binding: &Value,
) -> Result<Environment> {
    let mut runtime: Runtime = serde_json::from_value(
        crate::install::component_connections::files::read(state, "apps/runtime.json")?,
    )
    .map_err(|_| anyhow::anyhow!("installed application configuration unavailable"))?;
    ensure!(
        runtime.studio_env.get("FOUNDRY_BOOTSTRAP_ORGANIZATION_ID")
            == Some(&runtime.organization_id),
        "installed organization binding differs"
    );
    runtime.studio_env = component_binding(&runtime.studio_env, project, binding)?;
    crate::install::component_connections::files::write(
        state,
        "apps/runtime.json",
        &serde_json::to_vec_pretty(&runtime)?,
    )?;
    Ok(runtime.studio_env)
}
