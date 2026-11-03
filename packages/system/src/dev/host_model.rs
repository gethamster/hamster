//! Model access for the host Chief. Chief reasons in a team workspace sandbox for a project's
//! conversations, where OpenShell injects the Vertex token. Organization-level conversations
//! (the Chief panel when an organization has several projects, private memory and its
//! dreaming runs) run on the host, as they do in the cloud, where the host reaches Vertex
//! through its own identity. Locally the host gets a short-lived access token in a private
//! file, minted from the developer's ADC and renewed before it expires. The refresh grant
//! itself never leaves this process or the gateway.
use super::{gateway, layout::Layout, secrets};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{path::PathBuf, thread, time::Duration};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Renew this long before the token expires; Google's access tokens last an hour.
const MARGIN: Duration = Duration::from_secs(10 * 60);
const RETRY: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
struct Adc {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    expires_in: u64,
}

/// The file the host Chief reads its Vertex token from (`SYSTEM_AGENT_VERTEX_TOKEN_FILE`).
pub fn token_file(layout: &Layout) -> PathBuf {
    layout.path("host-vertex-token")
}

/// Mint the first token now, then keep it fresh on a background thread. Returns false, with
/// the reason printed, when the developer's ADC cannot mint one.
pub fn start(layout: &Layout) -> bool {
    let path = token_file(layout);
    let lifetime = match refresh(&path) {
        Ok(lifetime) => lifetime,
        Err(error) => {
            eprintln!(
                "[dev] Host Chief has no model access ({error:#}); organization-level Chief conversations and memory dreaming cannot reason. Run `gcloud auth application-default login` and restart."
            );
            return false;
        }
    };
    thread::spawn(move || {
        let mut wait = renew_after(lifetime);
        let mut reported = false;
        loop {
            thread::sleep(wait);
            wait = match refresh(&path) {
                Ok(lifetime) => {
                    reported = false;
                    renew_after(lifetime)
                }
                Err(error) => {
                    if !reported {
                        eprintln!("[dev] Host Chief model token renewal failed: {error:#}");
                        reported = true;
                    }
                    RETRY
                }
            };
        }
    });
    true
}

fn renew_after(lifetime: Duration) -> Duration {
    lifetime.saturating_sub(MARGIN).max(RETRY)
}

fn refresh(path: &std::path::Path) -> Result<Duration> {
    let (_, config) = gateway::gcloud_config()?;
    let adc: Adc = serde_json::from_slice(
        &std::fs::read(std::path::Path::new(&config).join("application_default_credentials.json"))
            .context("Google ADC is missing")?,
    )
    .context("Google ADC is not an authorized-user credential")?;
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &adc.client_id),
            ("client_secret", &adc.client_secret),
            ("refresh_token", &adc.refresh_token),
        ])
        .send()
        .context("Google token endpoint unreachable")?;
    if !response.status().is_success() {
        bail!("Google refused the ADC refresh ({})", response.status());
    }
    let grant: Grant = response.json().context("Google token response")?;
    secrets::private_file(path, grant.access_token.as_bytes())?;
    Ok(Duration::from_secs(grant.expires_in))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renews_ahead_of_expiry_but_never_spins() {
        assert_eq!(
            renew_after(Duration::from_secs(3599)),
            Duration::from_secs(2999)
        );
        assert_eq!(renew_after(Duration::from_secs(30)), RETRY);
    }
}
