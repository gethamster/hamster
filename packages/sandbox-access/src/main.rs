use anyhow::Context;
use std::{path::PathBuf, sync::Arc};
use system_sandbox_access::{
    App, config::Config, identity::Identity, proxy::Upstream, store::Store,
};
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Installers ask what this build's configuration accepts before they write it: an
    // older build exits here asking for its configuration file instead.
    if std::env::args().nth(1).as_deref() == Some("--capabilities") {
        println!("{}", system_sandbox_access::config::CAPABILITIES.join("\n"));
        return Ok(());
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_filter(log_filter(std::env::var("RUST_LOG").ok().as_deref())),
        )
        .with(platform_telemetry::ErrorLayer)
        .init();
    platform_telemetry::start("sandbox-access");
    let stop = system_sandbox_access::drain::stop_requests();
    let path = std::env::var_os("SANDBOX_ACCESS_CONFIG")
        .map(PathBuf::from)
        .context("SANDBOX_ACCESS_CONFIG must name the private configuration file")?;
    let config = Config::load(&path)?;
    let handover = system_sandbox_access::handover::time(
        std::env::var(system_sandbox_access::handover::VARIABLE)
            .ok()
            .as_deref(),
    )?;
    let ca = std::fs::read(&config.private_ca_file).context("read private CA")?;
    let http = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    // The store makes the state directory private before anything else is put in it.
    let store = Store::open_for_profile(
        &config.state_dir,
        config.deployment_profile,
        config.instance_id.as_deref(),
    )?;
    let fences = system_sandbox_access::fences::Fences::across(&config.state_dir.join("fences"))
        .context("open the sandbox fences in the state directory")?;
    let app = App {
        store,
        identity: Identity::load(&config)?,
        http,
        upstream: Upstream::new(&ca)?,
        config: Arc::new(config),
        limits: Default::default(),
        fences,
        github_apps: Default::default(),
        device_flows: Default::default(),
        drain: Default::default(),
        model_credentials: Default::default(),
    };
    // A release that starts the next instance beside this one binds the same port.
    let listener = system_service_lifecycle::listener::bind_shared(app.config.listen)?;
    if app.config.standard_runtime.is_some() {
        tokio::spawn(system_sandbox_access::follow_hosted_vertex_renewals(
            app.clone(),
        ));
    }
    system_sandbox_access::serve_handing_over(listener, app, stop, handover).await?;
    Ok(())
}

/// What the service log shows. Without `RUST_LOG` it shows warnings and errors: the
/// record of a stop (`drain`), an open stream ended by its authorization recheck or kept
/// without Studio's decision, and an exhausted admission window are warnings, and tracing's own default shows errors
/// only. A `RUST_LOG` that names no valid directive also leaves warnings on.
fn log_filter(configured: Option<&str>) -> tracing_subscriber::EnvFilter {
    configured
        .filter(|directives| !directives.trim().is_empty())
        .and_then(|directives| tracing_subscriber::EnvFilter::try_new(directives).ok())
        .unwrap_or_else(|| tracing_subscriber::EnvFilter::new("warn"))
        .add_directive(
            "system_sandbox_access::model_credentials=info"
                .parse()
                .expect("fixed audit directive"),
        )
}

#[cfg(test)]
mod tests {
    use super::log_filter;
    use tracing::Level;

    fn most_verbose(configured: Option<&str>) -> Option<Level> {
        log_filter(configured)
            .max_level_hint()
            .and_then(|level| level.into_level())
    }

    #[test]
    fn credential_audits_stay_visible_with_quiet_service_logs() {
        assert_eq!(most_verbose(None), Some(Level::INFO));
        assert_eq!(most_verbose(Some("")), Some(Level::INFO));
        assert_eq!(most_verbose(Some("error")), Some(Level::INFO));
        assert_eq!(
            most_verbose(Some("system_sandbox_access::limits=debug")),
            Some(Level::DEBUG)
        );
    }
}
