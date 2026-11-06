//! The thread's walkthrough: a Delivery agent sends the images it took of the app in this
//! sandbox, each with a caption that says what it shows, and the thread shows them in order.
//!
//! The agent takes the PNG itself with the sandbox's browser CLI; this module only
//! reads that file and sends it once, base64, like a code checkpoint part.
//!
//! Wire contract (capability `team.screenshot`):
//! ```json
//! {"operationId":"…","index":0,"kind":"image","caption":"…","side":"before","data":"<base64 PNG>"}
//! → {"screenshot":{"id":"…","index":0,"caption":"…","path":"/api/v1/threads/<id>/screenshots/<id>", …}}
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

/// What the item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Image,
}

/// Which side of a Before / After pair the item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// The base commit (merge-base with the default branch).
    Before,
    /// The final commit, after validation passes.
    After,
}

/// Add one captioned image to the thread's walkthrough.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Take {
    /// Stable ID; a retry with the same ID returns the same item.
    pub operation_id: String,
    /// The item's place in the walkthrough, 0 to 7. Sending an index again replaces its item.
    #[schemars(range(max = 7))]
    pub index: u8,
    pub kind: Kind,
    /// What the image shows, in plain text on one line.
    #[schemars(length(min = 1, max = 200))]
    pub caption: String,
    /// Set on both images of a Before / After pair, before at the lower index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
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
        "{path} is larger than 1 MiB. Capture only the element or region that changed \
         and call thread_screenshot again."
    );
    ensure!(bytes.starts_with(PNG), "{path} is not a PNG image");
    Ok(bytes)
}

/// `thread_screenshot`: sends one walkthrough image to Studio for the thread.
pub async fn take(client: StudioClient, input: Take) -> anyhow::Result<Value> {
    let bytes = png(&input.path).await?;
    let mut args = json!({"operationId":input.operation_id,"index":input.index,"kind":input.kind,
        "caption":input.caption,"data":base64::engine::general_purpose::STANDARD.encode(bytes)});
    if let Some(side) = input.side {
        args["side"] = json!(side);
    }
    let result = client.execute(CAPABILITY, args).await?;
    Ok(json!({"screenshot": result.get("screenshot").cloned().unwrap_or(Value::Null)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_contract_names_an_index_caption_and_path() {
        let input: Take = serde_json::from_value(json!({"operationId":"shot-1","index":1,
            "kind":"image","caption":"After: the green button","side":"after","path":"/tmp/after.png"}))
        .unwrap();
        assert_eq!(
            (input.index, input.side, input.caption.as_str()),
            (1, Some(Side::After), "After: the green button")
        );
        let single: Take = serde_json::from_value(json!({"operationId":"s","index":0,
            "kind":"image","caption":"The settings page","path":"/tmp/a.png"}))
        .unwrap();
        assert_eq!(single.side, None);
        for bad in [
            json!({"operationId":"s","label":"before","path":"/tmp/a.png"}),
            json!({"operationId":"s","index":0,"kind":"video","caption":"c","path":"/tmp/a.png"}),
            json!({"operationId":"s","index":0,"kind":"image","caption":"c","side":"during","path":"/tmp/a.png"}),
            json!({"operationId":"s","index":-1,"kind":"image","caption":"c","path":"/tmp/a.png"}),
            json!({"operationId":"s","index":0,"kind":"image","path":"/tmp/a.png"}),
            json!({"operationId":"s","index":0,"kind":"image","caption":"c","path":"/tmp/a.png","data":"x"}),
            json!({"operationId":"s","index":0,"kind":"image","caption":"c"}),
            json!({"index":0,"kind":"image","caption":"c","path":"/tmp/a.png"}),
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
