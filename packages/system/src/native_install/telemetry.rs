//! Signals telemetry on a native install: ClickHouse, ClickStack, MongoDB and the
//! Signals collector.
//!
//! They hold about 1 GB of memory and only Signals' trace, error and metric views use
//! them, so a new local install starts with them off (`system signals on` starts them).
//! The choice is kept in the installation state and every start follows it. An install
//! with no recorded choice, such as one from before it existed, keeps them on. Studio
//! is told at launch (`STUDIO_SIGNALS_TELEMETRY=off`) so its telemetry views say that
//! telemetry is off instead of failing. The small Signals service keeps running.
use super::*;

/// The services Signals telemetry is made of, as native catalogs name them. The
/// collector writes to ClickHouse and stops when ClickHouse is not running.
pub(super) const SERVICES: [&str; 5] = [
    "clickhouse",
    "clickstack",
    "clickstack-api",
    "mongodb",
    "signals-collector",
];
const CHOICE: &str = "config/signals-telemetry.json";

/// Whether Signals telemetry runs on this install.
pub(super) fn on(state: &Path) -> Result<bool> {
    let path = paths::under(state, CHOICE)?;
    if !path.exists() {
        return Ok(true);
    }
    let choice: Value =
        serde_json::from_slice(&fs::read(path)?).context("invalid Signals telemetry choice")?;
    choice["enabled"]
        .as_bool()
        .context("invalid Signals telemetry choice")
}

/// Records whether Signals telemetry runs on this install.
pub(super) fn choose(state: &Path, enabled: bool) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    paths::private_directory(&state.join("config"))?;
    let path = paths::under(state, CHOICE)?;
    let temporary = path.with_extension("json.partial");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    std::io::Write::write_all(
        &mut file,
        &serde_json::to_vec(&json!({"schemaVersion": 1, "enabled": enabled}))?,
    )?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// A new local install starts with Signals telemetry off; hosted tenants keep it on.
pub(super) fn choose_for_new_install(state: &Path, scope: &str) -> Result<()> {
    if scope == "local" && !paths::under(state, CHOICE)?.exists() {
        choose(state, false)?;
    }
    Ok(())
}

/// The catalog's telemetry services this install does not run now.
pub(super) fn off_services(catalog: &Catalog, state: &Path) -> Result<Vec<String>> {
    if on(state)? {
        return Ok(Vec::new());
    }
    Ok(SERVICES
        .iter()
        .filter(|name| catalog.profile.services.contains_key(**name))
        .map(|name| (*name).to_owned())
        .collect())
}

/// `system signals on|off`: records the choice, starts or stops the telemetry services
/// and restarts Studio so its telemetry views follow it.
pub(super) fn switch(catalog: &Catalog, state: &Path, enabled: bool) -> Result<Value> {
    let services: Vec<String> = SERVICES
        .iter()
        .filter(|name| catalog.profile.services.contains_key(**name))
        .map(|name| (*name).to_owned())
        .collect();
    ensure!(
        !services.is_empty(),
        "this installation has no Signals telemetry services"
    );
    choose(state, enabled)?;
    if !enabled {
        runtime::stop_selected(catalog, state, &services)?;
    }
    let studio = ["studio".to_owned()];
    if catalog.profile.services.contains_key("studio") {
        eprintln!("Restarting Studio so it follows the change…");
        runtime::stop_selected(catalog, state, &studio)?;
    }
    let mut selected = studio.to_vec();
    if enabled {
        eprintln!(
            "Starting Signals telemetry (ClickHouse, ClickStack, MongoDB and the collector)…"
        );
        selected.extend(services);
    }
    let mut report = runtime::start_selected(catalog, state, &selected)?;
    report["signalsTelemetry"] = json!(if enabled { "on" } else { "off" });
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_local_install_starts_with_telemetry_off() -> Result<()> {
        let (local, tenant) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let (local, tenant) = (local.path().canonicalize()?, tenant.path().canonicalize()?);
        assert!(on(&local)?, "no recorded choice keeps telemetry on");
        choose_for_new_install(&local, "local")?;
        assert!(!on(&local)?);
        choose(&local, true)?;
        choose_for_new_install(&local, "local")?;
        assert!(on(&local)?, "a recorded choice is never replaced");
        choose_for_new_install(&tenant, "tenant")?;
        assert!(on(&tenant)?);
        Ok(())
    }

    #[test]
    fn telemetry_off_also_stops_the_signals_collector() -> Result<()> {
        let artifact = json!({"archive":"a.tar.gz","sha256":"1".repeat(64),"bytes":1,"platform":{"os":"linux","architecture":"x86_64"},"sourceCommit":"2".repeat(40)});
        let service = json!({"artifact":"a","role":"service","executable":"a","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]});
        let order = ["clickhouse", "signals-collector", "signals", "studio"];
        let services: serde_json::Map<String, Value> = order
            .iter()
            .map(|name| ((*name).to_owned(), service.clone()))
            .collect();
        let catalog: Catalog = serde_json::from_value(
            json!({"schemaVersion":1,"profile":{"schemaVersion":1,"name":"telemetry","artifacts":{"a":artifact},"services":services},"order":order,"files":[]}),
        )?;
        let state = tempfile::tempdir()?;
        let state = state.path().canonicalize()?;
        choose(&state, false)?;
        assert_eq!(
            off_services(&catalog, &state)?,
            ["clickhouse", "signals-collector"],
            "Signals itself keeps running"
        );
        choose(&state, true)?;
        assert!(off_services(&catalog, &state)?.is_empty());
        Ok(())
    }
}
