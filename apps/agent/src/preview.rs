//! Thread previews: a Delivery agent declares up to 4 HTTP ports that its app serves on
//! this sandbox's loopback, and Studio shows a Preview link on the thread.
//!
//! The app shares this sandbox's loopback, so the agent checks it answers before Studio
//! records anything. A declaration names the command that starts the app, so the next
//! generation of this thread can start it again (see [`crate::preview_runtime`]).
//!
//! Wire contract (capability `team.preview`):
//! ```json
//! {"operationId":"…","port":3000,"name":"web","start":"cd /sandbox/app && npm run dev"}
//! → {"preview":{"port":3000,"name":"web","operationId":"…","start":"…","sandboxId":"tm-…","generation":4,"at":"…","active":true}}
//! ```
use crate::client::StudioClient;
use anyhow::ensure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

pub const CAPABILITY: &str = "team.preview";
/// Ports this agent itself serves inside the sandbox (agent and System relay).
const RESERVED: [u16; 2] = [18785, 18786];
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Show the app this thread runs as a Preview link in the thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Open {
    /// Stable ID for this call; a repeat for the same port returns the first preview.
    pub operation_id: String,
    /// The TCP port the app listens on inside this sandbox (1024-65535).
    pub port: u16,
    /// A short label, lowercase letters, digits and hyphens, such as `web`.
    pub name: String,
    /// The shell command that starts the app from a fresh boot of this sandbox, such as
    /// `cd /sandbox/app && npm run dev -- --port 3000`. One line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

impl Open {
    /// Argument checks that need no sandbox.
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.operation_id.is_empty()
                && self.operation_id.len() <= 128
                && self
                    .operation_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')),
            "operationId must be 1-128 letters, digits, '-', '_', '.' or ':'"
        );
        validate_preview(self.port, &self.name, self.start.as_deref())
    }
}

/// A preview the previous generation declared with a start command; the owner places
/// these in `previews.json` for the next boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restorable {
    pub port: u16,
    pub name: String,
    pub start: String,
}

impl Restorable {
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_preview(self.port, &self.name, Some(&self.start))
    }
}

fn validate_preview(port: u16, name: &str, start: Option<&str>) -> anyhow::Result<()> {
    ensure!(
        port >= 1024 && !RESERVED.contains(&port),
        "port must be between 1024 and 65535 and not one of System's own ports {RESERVED:?}"
    );
    ensure!(
        !name.is_empty()
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "name must be 1-32 lowercase letters, digits or hyphens"
    );
    if let Some(start) = start {
        ensure!(
            !start.is_empty() && start.len() <= 1024 && !start.contains(['\0', '\n']),
            "start must be one line of 1-1024 bytes"
        );
    }
    Ok(())
}

/// Whether `GET http://127.0.0.1:<port>/` answers 200-399, without a proxy or redirects.
pub async fn answers(port: u16) -> bool {
    let Ok(http) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_TIMEOUT)
        .build()
    else {
        return false;
    };
    http.get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .is_ok_and(|response| (200..400).contains(&response.status().as_u16()))
}

/// `preview_open`: requires a running app, then records the preview in Studio.
pub async fn open(client: StudioClient, input: Open) -> anyhow::Result<Value> {
    input.validate()?;
    ensure!(
        answers(input.port).await,
        "Nothing answered GET http://127.0.0.1:{port}/ with a 2xx or 3xx status in this \
         sandbox. Nothing was recorded. Start the app in the background on port {port} (bound \
         to 127.0.0.1 or 0.0.0.0), wait until it answers, then call preview_open again.",
        port = input.port
    );
    declare(&client, &input).await
}

/// Records a preview whose app already answers.
pub(crate) async fn declare(client: &StudioClient, input: &Open) -> anyhow::Result<Value> {
    let result = client
        .execute(CAPABILITY, serde_json::to_value(input)?)
        .await?;
    Ok(json!({"preview": result.get("preview").cloned().unwrap_or(Value::Null)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(port: u16, name: &str, start: Option<&str>) -> Open {
        Open {
            operation_id: "preview-1".into(),
            port,
            name: name.into(),
            start: start.map(str::to_owned),
        }
    }

    #[test]
    fn arguments_are_checked_before_anything_runs() {
        assert!(
            open(3000, "web", Some("cd /sandbox/app && npm run dev"))
                .validate()
                .is_ok()
        );
        assert!(open(3000, "web", None).validate().is_ok());
        assert!(open(65535, "a-1", None).validate().is_ok());
        for port in [0, 80, 1023, 18785, 18786] {
            assert!(open(port, "web", None).validate().is_err(), "{port}");
        }
        for name in ["", "Web", "web app", "web_app", &"a".repeat(33)] {
            assert!(open(3000, name, None).validate().is_err(), "{name}");
        }
        for start in ["", "npm start\nrm -rf /", "npm\0start", &"a".repeat(1025)] {
            assert!(
                open(3000, "web", Some(start)).validate().is_err(),
                "{start:?}"
            );
        }
        assert!(
            open(3000, "web", Some(&"a".repeat(1024)))
                .validate()
                .is_ok()
        );
        for id in ["", "a b", "a/b", &"a".repeat(129)] {
            let mut input = open(3000, "web", None);
            input.operation_id = id.into();
            assert!(input.validate().is_err(), "{id}");
        }
        let mut restore = open(3000, "web", None);
        restore.operation_id = format!("preview-restore:{}:3000", uuid::Uuid::new_v4());
        assert!(restore.validate().is_ok());
    }

    #[test]
    fn the_wire_form_omits_an_absent_start_and_refuses_unknown_fields() {
        assert_eq!(
            serde_json::to_value(open(3000, "web", None)).unwrap(),
            json!({"operationId":"preview-1","port":3000,"name":"web"})
        );
        assert!(
            serde_json::from_value::<Open>(
                json!({"operationId":"a","port":3000,"name":"web","path":"/"})
            )
            .is_err()
        );
    }

    /// One-request HTTP server answering every connection with `status`.
    async fn serving(status: u16) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).await;
                let response = format!(
                    "HTTP/1.1 {status} X\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn the_probe_passes_only_on_a_success_or_redirect_answer() {
        for status in [200, 204, 302, 399] {
            assert!(answers(serving(status).await).await, "{status}");
        }
        for status in [404, 500, 503] {
            assert!(!answers(serving(status).await).await, "{status}");
        }
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert!(!answers(closed).await);
    }
}
