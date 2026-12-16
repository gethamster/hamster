use super::{
    engine::{Engine, NativeHost},
    model::{ArtifactKind, identifier},
    plan::Request,
    source::{MetadataStorage, Storage},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum Action {
    #[default]
    Apply,
    Plan,
    Status,
    Pin,
    Unpin,
    Rollback,
    Poll,
    InstallReader,
}
#[derive(Debug)]
pub(super) struct Options {
    pub action: Action,
    pub request: Request,
    pub version: Option<String>,
    pub config: PathBuf,
    pub track: Option<crate::release_tracks::Track>,
    pub retired_services: std::collections::BTreeSet<String>,
    pub expected_manifest_digest: Option<String>,
    pub reader_source: Option<String>,
}
pub(super) fn options(args: &[String]) -> Result<Options> {
    let mut action = None;
    let mut component = None;
    let mut version = None;
    let mut config = None;
    let mut track = None;
    let mut retired_services = std::collections::BTreeSet::new();
    let mut expected_manifest_digest = None;
    let mut reader_source = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = match arg.as_str() {
            "--apply" | "apply" => Some(Action::Apply),
            "--plan" | "plan" => Some(Action::Plan),
            "--status" | "status" => Some(Action::Status),
            "--pin" | "pin" => Some(Action::Pin),
            "--unpin" | "unpin" => Some(Action::Unpin),
            "--rollback" | "rollback" => Some(Action::Rollback),
            "--poll" => Some(Action::Poll),
            "--install-reader" => Some(Action::InstallReader),
            "--expected-source-commit" => {
                let value = args
                    .next()
                    .context("expected-source-commit requires a commit")?;
                ensure!(
                    reader_source.is_none() && super::model::hex(value, 40),
                    "invalid reader source commit"
                );
                reader_source = Some(value.clone());
                None
            }
            "--component" | "--dependency" => {
                ensure!(
                    component.is_none(),
                    "select one component or dependency per update"
                );
                let id = args
                    .next()
                    .context("component selector requires an identity")?;
                ensure!(identifier(id), "invalid component identity");
                component = Some((
                    id.clone(),
                    if arg == "--component" {
                        ArtifactKind::Application
                    } else {
                        ArtifactKind::Dependency
                    },
                ));
                None
            }
            "--version" => {
                ensure!(version.is_none(), "duplicate release selector");
                let value = args.next().context("version requires a release identity")?;
                ensure!(identifier(value), "invalid release identity");
                version = Some(value.clone());
                None
            }
            "--track" => {
                ensure!(track.is_none(), "duplicate track selector");
                track = Some(args.next().context("track requires an identity")?.parse()?);
                None
            }
            "--retire-service" => {
                let name = args
                    .next()
                    .context("retire-service requires a service identity")?;
                ensure!(
                    identifier(name) && retired_services.insert(name.clone()),
                    "invalid or duplicate retired service"
                );
                None
            }
            "--expected-manifest-digest" => {
                let digest = args
                    .next()
                    .context("expected-manifest-digest requires a digest")?;
                ensure!(
                    expected_manifest_digest.is_none() && super::model::hex(digest, 64),
                    "invalid or duplicate expected manifest digest"
                );
                expected_manifest_digest = Some(digest.clone());
                None
            }
            "--host-config" => {
                ensure!(config.is_none(), "duplicate host config");
                config = Some(PathBuf::from(
                    args.next().context("host-config requires a path")?,
                ));
                None
            }
            _ => anyhow::bail!("unknown native update argument: {arg}"),
        };
        if let Some(next) = next {
            ensure!(action.is_none(), "select one update operation");
            action = Some(next)
        }
    }
    let action = action.unwrap_or_default();
    ensure!(
        track.is_none()
            || (component.is_none()
                && version.is_none()
                && !matches!(action, Action::Pin | Action::Unpin | Action::Rollback)),
        "track selection cannot be combined with component overrides or rollback"
    );
    if matches!(action, Action::Pin | Action::Unpin) {
        ensure!(
            component.is_some(),
            "pin operations require --component or --dependency"
        );
    }
    ensure!(
        action != Action::Pin || version.is_some(),
        "pin requires --version RELEASE"
    );
    if matches!(action, Action::Status | Action::Rollback | Action::Poll) {
        ensure!(
            component.is_none() && version.is_none(),
            "this operation does not accept artifact selectors"
        );
    }
    ensure!(
        action != Action::Unpin || version.is_none(),
        "unpin does not accept a version"
    );
    ensure!(
        retired_services.is_empty()
            || (matches!(action, Action::Plan | Action::Apply)
                && component.is_none()
                && version.is_none()),
        "retirement requires a complete track plan or explicit apply"
    );
    ensure!(
        expected_manifest_digest.is_none() || !retired_services.is_empty(),
        "expected digest requires explicit retirement"
    );
    ensure!(
        retired_services.is_empty()
            || action != Action::Apply
            || expected_manifest_digest.is_some(),
        "retirement apply requires the reviewed expected manifest digest"
    );
    ensure!(
        reader_source.is_none() || action == Action::InstallReader,
        "expected source applies only to reader installation"
    );
    ensure!(
        action != Action::InstallReader
            || (version.is_some()
                && component.is_none()
                && track.is_none()
                && retired_services.is_empty()),
        "reader installation requires only an explicit release"
    );
    Ok(Options {
        action,
        request: Request {
            artifact: component,
        },
        version,
        config: config.unwrap_or_else(|| PathBuf::from("/etc/system/host.json")),
        track,
        retired_services,
        expected_manifest_digest,
        reader_source,
    })
}
fn checked_config(path: &Path) -> Result<crate::native_host::Config> {
    let config = crate::native_host::Config::read(path)?;
    // Validate host ancestry before Engine::new can initialize or repair updater state.
    crate::native_install::host::verify_update_parents(&config)?;
    Ok(config)
}
fn check_policy(config: &crate::native_host::Config, options: &Options) -> Result<()> {
    if config.general_release_only {
        ensure!(
            options
                .track
                .is_none_or(|track| track == crate::release_tracks::Track::GeneralRelease),
            "operator policy permits only general-release"
        );
        ensure!(
            options.version.is_none()
                && options.request.artifact.is_none()
                && !matches!(
                    options.action,
                    Action::Pin | Action::Unpin | Action::InstallReader
                ),
            "operator policy requires a complete signed general-release track update"
        );
    }
    Ok(())
}
pub(super) fn run(args: &[String]) -> Result<Value> {
    let options = options(args)?;
    ensure!(
        cfg!(target_os = "linux") && unsafe { libc::geteuid() } == 0,
        "native host updates require root on Linux"
    );
    let config = checked_config(&options.config)?;
    check_policy(&config, &options)?;
    let source = MetadataStorage::for_uri(&config.update_manifest_uri)?;
    let host = NativeHost {
        config_path: options.config,
    };
    let engine = Engine::new(&config, &source, &host)?;
    if options.action == Action::InstallReader {
        return engine.install_reader(
            options
                .version
                .as_deref()
                .context("reader release required")?,
            options.reader_source.as_deref(),
        );
    }
    if let Some(track) = options.track {
        engine.select_track(track)?;
    }
    if !options.retired_services.is_empty() {
        return engine.retire_services(
            options.action == Action::Plan,
            &options.retired_services,
            options.expected_manifest_digest.as_deref(),
        );
    }
    if options.version.is_none() && options.request.artifact.is_none() {
        let selected = match options.action {
            Action::Plan => engine.maybe_plan_track()?,
            Action::Apply => engine.maybe_apply_track()?,
            _ => None,
        };
        if let Some(selected) = selected {
            return Ok(selected);
        }
    }
    let uri = options
        .version
        .as_ref()
        .map(|v| super::compose::immutable_manifest(v, &config.update_manifest_uri))
        .transpose()?
        .unwrap_or_else(|| config.update_manifest_uri.clone());
    match options.action {
        Action::Status => engine.status(),
        Action::InstallReader => {
            unreachable!("reader installation handled before application update")
        }
        Action::Plan => engine.plan(&uri, &options.request, &BTreeMap::new()),
        Action::Apply => engine.apply(&uri, &options.request, &BTreeMap::new()),
        Action::Rollback => engine.rollback(),
        Action::Pin | Action::Unpin => engine.pin(
            &options.request.artifact.context("component required")?.0,
            options.version.as_deref(),
        ),
        Action::Poll => {
            let result = engine.poll();
            let status = result
                .as_ref()
                .ok()
                .and_then(|v| v["status"].as_str())
                .unwrap_or("failed");
            let report = (|| {
                let (instance, image) = source.instance()?;
                let observed = engine.observed(status, &instance, &image)?;
                source.report(
                    &config.status_bucket,
                    &format!("{}current.json", config.status_prefix),
                    &serde_json::to_vec(&observed)?,
                )
            })();
            if super::platform_telemetry::sync(&config, &source).is_err() {
                eprintln!("Platform telemetry key synchronization pending");
            }
            report?;
            result
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| (*s).into()).collect()
    }
    #[test]
    fn protected_cli_rejects_track_and_direct_release_bypasses_before_engine_creation() -> Result<()>
    {
        let config: crate::native_host::Config = serde_json::from_value(serde_json::json!({
            "schema_version":1,"settings_updates_enabled":false,"general_release_only":true,
            "tenant_id":"tenant","public_origin":"https://tenant.example.com",
            "state_dir":"/var/lib/system","release_dir":"/opt/system","catalog_path":"/opt/system/catalog.json",
            "enrollment":"deferred","artifact_bucket":"system-artifacts","status_bucket":"system-status",
            "status_prefix":"runtime-status/tenant/","update_manifest_uri":"gs://system-artifacts/channels/stable.json",
            "trusted_public_key":"/etc/system/key.pem","initial_track":"general-release"
        }))?;
        for input in [
            vec!["--track", "early-release"],
            vec!["--track", "developer-preview"],
            vec!["--version", "r2"],
            vec!["--component", "studio"],
            vec!["--install-reader", "--version", "r2"],
        ] {
            assert!(check_policy(&config, &options(&args(&input))?).is_err());
        }
        assert!(options(&args(&["--track", "unknown"])).is_err());
        check_policy(&config, &options(&args(&["--track", "general-release"]))?)?;
        check_policy(&config, &options(&[])?)?;
        Ok(())
    }
    #[test]
    fn reader_install_requires_an_explicit_release_and_separate_source_expectation() {
        assert!(options(&args(&["--install-reader"])).is_err());
        assert!(
            options(&args(&[
                "--install-reader",
                "--version",
                "reader",
                "--component",
                "agent"
            ]))
            .is_err()
        );
        assert!(
            options(&args(&[
                "--version",
                "reader",
                "--expected-source-commit",
                &"a".repeat(40)
            ]))
            .is_err()
        );
        let selected = options(&args(&[
            "--install-reader",
            "--version",
            "reader",
            "--expected-source-commit",
            &"a".repeat(40),
        ]))
        .unwrap();
        assert_eq!(selected.action, Action::InstallReader);
        assert_eq!(selected.reader_source, Some("a".repeat(40)));
    }

    #[test]
    fn cli_selectors_are_explicit_and_unambiguous() {
        assert_eq!(options(&[]).expect("default").action, Action::Apply);
        let o = options(&args(&[
            "--plan",
            "--component",
            "studio",
            "--version",
            "r1",
        ]))
        .expect("plan");
        assert_eq!(o.action, Action::Plan);
        assert_eq!(o.version.as_deref(), Some("r1"));
        assert_eq!(
            o.request.artifact,
            Some(("studio".into(), ArtifactKind::Application))
        );
        for bad in [
            vec!["--pin"],
            vec!["--pin", "--component", "studio"],
            vec!["--status", "--component", "studio"],
            vec!["--apply", "--plan"],
            vec!["--dependency", "../x"],
            vec!["--component", "studio", "--dependency", "postgresql"],
            vec!["--version"],
            vec!["--host-config"],
            vec!["unknown"],
        ] {
            assert!(options(&args(&bad)).is_err(), "{bad:?}");
        }
    }
    #[test]
    fn cli_rejects_untrusted_update_parents_before_state_initialization() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let _policy = crate::native_host::mock::Guard::new();
        for relative in [
            "",
            "updates",
            "updates/prepared",
            "updates/prepared/artifacts",
        ] {
            let temporary = tempfile::tempdir()?;
            let root = temporary.path().canonicalize()?;
            let state = root.join("data");
            let unsafe_parent = state.join(relative);
            fs::create_dir_all(&unsafe_parent)?;
            fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o777))?;
            let config = serde_json::json!({
                "schema_version":1,"installation_id":"","tenant_id":"tenant-a",
                "public_origin":"https://tenant-a.tryhamster.dev","state_dir":state,
                "release_dir":root.join("release"),"catalog_path":root.join("release/native.json"),
                "enrollment":"deferred","artifact_bucket":"system-test-system-artifacts",
                "status_bucket":"system-test-tenant-state","status_prefix":"runtime-status/tenant-a/",
                "update_manifest_uri":"gs://system-test-system-artifacts/channels/stable.json",
                "trusted_public_key":root.join("public.pem")
            });
            let path = root.join("host.json");
            fs::write(&path, serde_json::to_vec(&config)?)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            assert!(
                checked_config(&path).is_err(),
                "unsafe {relative} must be rejected"
            );
            assert_eq!(
                fs::metadata(&unsafe_parent)?.permissions().mode() & 0o777,
                0o777
            );
            assert!(!state.join("updates/selection.json").exists());
            assert!(!state.join(".maintenance.lock").exists());
            fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o755))?;
            assert!(
                checked_config(&path).is_ok(),
                "protected {relative} is valid"
            );
            assert!(!state.join("updates/selection.json").exists());
            assert!(!state.join(".maintenance.lock").exists());
        }
        Ok(())
    }
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    #[test]
    fn retirement_flags_are_explicit_and_not_background_capabilities() {
        let parse =
            |args: &[&str]| options(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(parse(&["--plan", "--retire-service", "admission"]).is_ok());
        assert!(parse(&["--apply", "--retire-service", "admission"]).is_err());
        let digest = "a".repeat(64);
        assert!(
            parse(&[
                "--apply",
                "--retire-service",
                "admission",
                "--expected-manifest-digest",
                &digest
            ])
            .is_ok()
        );
        for op in ["--poll", "--status", "--rollback"] {
            assert!(
                parse(&[
                    op,
                    "--retire-service",
                    "admission",
                    "--expected-manifest-digest",
                    &digest
                ])
                .is_err()
            );
        }
        assert!(
            parse(&[
                "--plan",
                "--retire-service",
                "admission",
                "--retire-service",
                "admission"
            ])
            .is_err()
        );
    }
}
