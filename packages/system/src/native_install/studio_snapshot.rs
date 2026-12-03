//! The Studio database as it was before an update replaced Studio.
//!
//! A newer Studio migrates the database when it starts. If the same update then fails and
//! rolls back, the previous Studio may not start over that schema: it may predate the
//! tolerance for newer migrations, or a migration may change what it reads. The update
//! therefore dumps the database before it stops the previous Studio, and the automatic
//! rollback of that same update restores the dump before it starts the previous Studio
//! again. The new Studio ran only inside that update, during its readiness window, so the
//! restore discards at most what it wrote there. The dump is removed when the update is
//! committed, so a later explicit rollback never discards data people saved since.
use super::*;
use std::{
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

const DIRECTORY: &str = "updates/studio-snapshot";
const DUMP: &str = "studio.dump";
const RECORD: &str = "record.json";
const DATABASE: &str = "studio";
/// Space left free after the dump, as the native preparer keeps.
const RESERVE: u64 = 512 * 1024 * 1024;

/// Which Studio builds the dump lies between.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    from: String,
    to: String,
}

fn studio(catalog: &Catalog) -> Option<&str> {
    let service = catalog.profile.services.get("studio")?;
    Some(
        catalog
            .profile
            .artifacts
            .get(&service.artifact)?
            .sha256
            .as_str(),
    )
}

/// The update from `previous` to `next` replaces Studio while the database this
/// installation owns for it keeps running.
fn replaces_studio(previous: &Catalog, next: &Catalog, services: &[String], state: &Path) -> bool {
    services.iter().any(|name| name == "studio")
        && !services.iter().any(|name| name == "postgres")
        && next
            .profile
            .services
            .get("postgres")
            .is_some_and(|service| service.ports.contains_key("http"))
        && state.join("apps/postgres-env.json").is_file()
        && studio(previous).is_some()
        && studio(previous) != studio(next)
}

/// A command running one PostgreSQL client tool from the installed database artifact,
/// connected to the installation's database as its owner.
fn client(catalog: &Catalog, state: &Path, tool: &str, arguments: &[&str]) -> Result<Command> {
    let mut profile = catalog.profile.clone();
    let service = profile
        .services
        .get_mut("postgres")
        .context("native database service missing")?;
    let port = *service
        .ports
        .get("http")
        .context("native database port missing")?;
    service.executable = format!("bin/{tool}");
    service.arguments = ["-h", "127.0.0.1", "-p", &port.to_string(), "-U", "system"]
        .into_iter()
        .chain(arguments.iter().copied())
        .map(str::to_owned)
        .collect();
    profile.validate()?;
    let mut command = native_profile::launch::command(&profile, "postgres", state)?;
    let credentials: Value =
        serde_json::from_slice(&fs::read(paths::under(state, "apps/postgres-env.json")?)?)?;
    command.env(
        "PGPASSWORD",
        credentials["POSTGRES_PASSWORD"]
            .as_str()
            .context("native database credential missing")?,
    );
    command.stdin(Stdio::null());
    Ok(command)
}

fn run(mut command: Command, what: &str) -> Result<String> {
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "{what} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Refuse the update before anything stops when the dump would not fit.
pub(super) fn admit(
    previous: &Catalog,
    next: &Catalog,
    services: &[String],
    state: &Path,
) -> Result<()> {
    if !replaces_studio(previous, next, services, state) {
        return Ok(());
    }
    let size: u64 = run(
        client(
            previous,
            state,
            "psql",
            &[
                "-d",
                DATABASE,
                "-Atc",
                "SELECT pg_database_size(current_database())",
            ],
        )?,
        "measuring the Studio database",
    )?
    .trim()
    .parse()
    .context("invalid Studio database size")?;
    let free = fs2::available_space(state)?;
    ensure!(
        free >= size.saturating_add(RESERVE),
        "not enough free disk to keep a copy of the Studio database during the update: {} MiB free, {} MiB needed; free some space and try again",
        free / (1024 * 1024),
        size.saturating_add(RESERVE) / (1024 * 1024)
    );
    Ok(())
}

/// Dump the database the previous Studio uses, while it still runs.
pub(super) fn take(
    previous: &Catalog,
    next: &Catalog,
    services: &[String],
    state: &Path,
) -> Result<()> {
    if !replaces_studio(previous, next, services, state) {
        return Ok(());
    }
    let directory = paths::under(state, DIRECTORY)?;
    if directory.exists() {
        fs::remove_dir_all(&directory)?;
    }
    fs::create_dir_all(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    let dump = directory.join(DUMP);
    run(
        client(
            previous,
            state,
            "pg_dump",
            &[
                "-d",
                DATABASE,
                "-Fc",
                "-f",
                dump.to_str().context("invalid snapshot path")?,
            ],
        )?,
        "copying the Studio database",
    )?;
    write_json(
        &directory.join(RECORD),
        &Record {
            from: studio(previous)
                .context("previous Studio missing")?
                .to_owned(),
            to: studio(next).context("next Studio missing")?.to_owned(),
        },
    )
}

/// Whether moving from `current` back to `rollback` is the rollback of the update that
/// took the copy.
pub(super) fn rolls_back(current: &Catalog, rollback: &Catalog, state: &Path) -> Result<bool> {
    let Ok(raw) = fs::read(paths::under(state, DIRECTORY)?.join(RECORD)) else {
        return Ok(false);
    };
    let record: Record = serde_json::from_slice(&raw)?;
    Ok(Some(record.to.as_str()) == studio(current)
        && Some(record.from.as_str()) == studio(rollback))
}

/// In the automatic rollback of the update that took the dump, put the database back
/// before the previous Studio starts. Returns whether it restored.
pub(super) fn restore(current: &Catalog, rollback: &Catalog, state: &Path) -> Result<bool> {
    if !rolls_back(current, rollback, state)? {
        return Ok(false);
    }
    let directory = paths::under(state, DIRECTORY)?;
    let dump = directory.join(DUMP);
    run(
        client(
            rollback,
            state,
            "psql",
            &[
                "-d",
                "postgres",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                "DROP DATABASE IF EXISTS studio WITH (FORCE)",
            ],
        )?,
        "removing the migrated Studio database",
    )?;
    run(
        client(
            rollback,
            state,
            "pg_restore",
            &[
                "-d",
                "postgres",
                "--create",
                "--exit-on-error",
                dump.to_str().context("invalid snapshot path")?,
            ],
        )?,
        "restoring the Studio database",
    )?;
    fs::remove_dir_all(&directory)?;
    Ok(true)
}

/// The update was committed: its rollback copy is no longer needed.
pub(super) fn discard(state: &Path) -> Result<()> {
    match fs::remove_dir_all(paths::under(state, DIRECTORY)?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(studio: &str) -> Catalog {
        serde_json::from_value(json!({
            "schemaVersion":1,"completeSystem":true,
            "profile":{"schemaVersion":1,"name":"test","artifacts":{
                "studio":{"archive":"studio.tar.gz","sha256":studio,"bytes":1,"sourceCommit":"c","platform":{"os":"linux","architecture":"x86_64"}},
                "postgres":{"archive":"pg.tar.gz","sha256":"p","bytes":1,"sourceCommit":"c","platform":{"os":"linux","architecture":"x86_64"}}},
              "services":{
                "studio":{"artifact":"studio","role":"service","stateDirectories":[],"executable":"bin/studio","arguments":[],"ports":{"http":1},"environment":{},"inheritEnvironment":[]},
                "postgres":{"artifact":"postgres","role":"service","stateDirectories":[],"executable":"bin/postgres","arguments":[],"ports":{"http":2},"environment":{},"inheritEnvironment":[]}}},
            "order":["postgres","studio"],"files":[],"initialise":[],"readiness":{}
        }))
        .unwrap()
    }

    #[test]
    fn only_an_update_that_replaces_studio_over_a_running_database_takes_a_copy() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let state = temporary.path();
        let (old, new) = (catalog("a"), catalog("b"));
        let studio = vec!["studio".to_owned()];
        // Not before this installation owns a Studio database.
        assert!(!replaces_studio(&old, &new, &studio, state));
        fs::create_dir_all(state.join("apps"))?;
        fs::write(state.join("apps/postgres-env.json"), "{}")?;
        assert!(replaces_studio(&old, &new, &studio, state));
        assert!(!replaces_studio(&old, &old, &studio, state));
        assert!(!replaces_studio(
            &old,
            &new,
            &["releases".to_owned()],
            state
        ));
        assert!(!replaces_studio(
            &old,
            &new,
            &["postgres".to_owned(), "studio".to_owned()],
            state
        ));
        Ok(())
    }

    #[test]
    fn a_copy_is_restored_only_by_the_rollback_of_its_own_update() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let state = temporary.path().canonicalize()?;
        let directory = state.join(DIRECTORY);
        fs::create_dir_all(&directory)?;
        write_json(
            &directory.join(RECORD),
            &Record {
                from: "a".into(),
                to: "b".into(),
            },
        )?;
        // A forward step to the same build, or a rollback to another build, restores nothing.
        assert!(!restore(&catalog("a"), &catalog("b"), &state)?);
        assert!(!restore(&catalog("b"), &catalog("c"), &state)?);
        assert!(directory.join(RECORD).exists());
        discard(&state)?;
        assert!(!directory.exists());
        // Without a copy, a rollback restores nothing.
        assert!(!restore(&catalog("b"), &catalog("a"), &state)?);
        Ok(())
    }
}
