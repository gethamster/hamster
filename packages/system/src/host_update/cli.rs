use super::{
    engine::{Engine, NativeHost},
    model::{ArtifactKind, identifier},
    plan::Request,
    source::{MetadataStorage, Storage},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};
#[derive(Debug, Default, PartialEq, Eq)]
enum Action {
    #[default]
    Apply,
    Plan,
    Status,
    Pin,
    Unpin,
    Rollback,
    Poll,
}
#[derive(Debug)]
struct Options {
    action: Action,
    request: Request,
    version: Option<String>,
    config: PathBuf,
}
fn options(args: &[String]) -> Result<Options> {
    let mut action = None;
    let mut component = None;
    let mut version = None;
    let mut config = None;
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
    Ok(Options {
        action,
        request: Request {
            artifact: component,
        },
        version,
        config: config.unwrap_or_else(|| PathBuf::from("/etc/system/host.json")),
    })
}
pub(super) fn run(args: &[String]) -> Result<Value> {
    let options = options(args)?;
    ensure!(
        cfg!(target_os = "linux") && unsafe { libc::geteuid() } == 0,
        "native host updates require root on Linux"
    );
    let config = crate::native_host::Config::read(&options.config)?;
    let source = MetadataStorage::new()?;
    let host = NativeHost {
        config_path: options.config,
    };
    let engine = Engine::new(&config, &source, &host)?;
    let uri = options
        .version
        .as_ref()
        .map(|v| super::compose::immutable_manifest(v))
        .transpose()?
        .unwrap_or_else(|| config.update_manifest_uri.clone());
    match options.action {
        Action::Status => engine.status(),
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
            let (instance, image) = source.instance()?;
            let observed = engine.observed(status, &instance, &image)?;
            source.report(
                &config.status_bucket,
                &format!("{}current.json", config.status_prefix),
                &serde_json::to_vec(&observed)?,
            )?;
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
}
