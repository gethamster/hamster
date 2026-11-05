//! Thread screenshots: a Delivery agent sends a PNG it took of the app in this
//! sandbox, labelled before or after its change, and the thread shows it.
//!
//! The agent takes the PNG itself with the sandbox's browser CLI; this module only
//! reads that file and sends it once, base64, like a code checkpoint part.
//!
//! Wire contract (capability `team.screenshot`):
//! ```json
//! {"operationId":"…","label":"before","data":"<base64 PNG>"}
//! → {"screenshot":{"id":"…","label":"before","path":"/api/v1/threads/<id>/screenshots/<id>", …}}
//! ```
use crate::client::StudioClient;
use anyhow::{Context, ensure};
use base64::Engine;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::AsyncReadExt;

pub const CAPABILITY: &str = "team.screenshot";
/// Studio's limit; the base64 request stays inside the 2 MiB body and relay limits.
pub const MAX_BYTES: u64 = 1024 * 1024;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Which commit the screenshot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Label {
    /// The base commit (merge-base with the default branch).
    Before,
    /// The final commit, after validation passes.
    After,
}

/// Attach a before or after screenshot of the app to the thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Take {
    /// Stable ID; a retry with the same ID returns the same screenshot.
    pub operation_id: String,
    pub label: Label,
    /// Absolute path of the PNG in this sandbox, at most 1 MiB.
    pub path: String,
}

/// The PNG at `path`, refused unless it is one of at most [`MAX_BYTES`].
async fn png(path: &str) -> anyhow::Result<Vec<u8>> {
    ensure!(
        Path::new(path).is_absolute(),
        "path must be the absolute path of a PNG in this sandbox"
    );
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .with_context(|| format!("read {path}"))?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("read {path}"))?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "{path} is larger than 1 MiB. Take a smaller screenshot (for example a 1280x800 \
         viewport rather than the full page) and call thread_screenshot again."
    );
    ensure!(bytes.starts_with(PNG), "{path} is not a PNG image");
    Ok(bytes)
}

/// `thread_screenshot`: sends one PNG to Studio for the thread.
pub async fn take(client: StudioClient, input: Take) -> anyhow::Result<Value> {
    let bytes = png(&input.path).await?;
    let result = client
        .execute(
            CAPABILITY,
            json!({"operationId":input.operation_id,"label":input.label,
                "data":base64::engine::general_purpose::STANDARD.encode(bytes)}),
        )
        .await?;
    Ok(json!({"screenshot": result.get("screenshot").cloned().unwrap_or(Value::Null)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_contract_names_a_label_and_path() {
        let input: Take = serde_json::from_value(
            json!({"operationId":"shot-1","label":"after","path":"/tmp/after.png"}),
        )
        .unwrap();
        assert_eq!(input.label, Label::After);
        for bad in [
            json!({"operationId":"s","label":"during","path":"/tmp/a.png"}),
            json!({"operationId":"s","label":"before","path":"/tmp/a.png","data":"x"}),
            json!({"operationId":"s","label":"before","path":"/tmp/a.png","route":"/"}),
            json!({"operationId":"s","label":"before"}),
            json!({"label":"before","path":"/tmp/a.png"}),
        ] {
            assert!(
                serde_json::from_value::<Take>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn only_a_png_of_at_most_one_mebibyte_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let mut largest = PNG.to_vec();
        largest.resize(MAX_BYTES as usize, 7);
        assert_eq!(png(&file("ok.png", &largest)).await.unwrap(), largest);
        largest.push(7);
        assert!(png(&file("big.png", &largest)).await.is_err());
        assert!(png(&file("a.gif", b"GIF89a")).await.is_err());
        assert!(png("relative.png").await.is_err());
        assert!(
            png(&dir.path().join("missing.png").to_string_lossy())
                .await
                .is_err()
        );
    }
}
