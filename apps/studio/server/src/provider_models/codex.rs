//! Discover models for the authorized connection. Never share a subscription
//! catalog across connections or read the operator's CLI credentials.
use super::*;
use crate::sandbox_access::SandboxAccess;
use std::{path::Path, time::Duration};
use system_provider_library::codex_models::{self, Model};
use tokio::io::AsyncReadExt;

pub(super) async fn models(row: &PgRow) -> Vec<Value> {
    let provider: String = row.get("provider_name");
    let config: Value = row.get("public_config");
    let remote = async {
        SandboxAccess::from_env()?
            .codex_models(&provider, config["accountId"].as_str()?)
            .await
            .ok()
    };
    let discovered = tokio::time::timeout(Duration::from_secs(8), remote)
        .await
        .ok()
        .flatten();
    // Reading the host user's CLI cache by default would expose a different
    // account's model list on a shared server. Only use an operator-provided file.
    let cache = studio_core::env::var_os("STUDIO_CODEX_MODELS_CACHE");
    choose(discovered, cache.as_deref().map(Path::new)).await
}

async fn choose(remote: Option<Vec<Model>>, cache: Option<&Path>) -> Vec<Value> {
    let models = match remote {
        Some(models) if !models.is_empty() => Some(models),
        _ => match cache {
            Some(path) => cached(path).await,
            None => None,
        },
    };
    match models {
        Some(models) => models.into_iter().map(|m| json!(m)).collect(),
        None => crate::providers::codex_models(),
    }
}

async fn cached(path: &Path) -> Option<Vec<Model>> {
    if !path.is_absolute() || !tokio::fs::metadata(path).await.ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .ok()?
        .take(codex_models::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    codex_models::visible(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn live_catalog_wins_then_cache_tracks_changes_then_bundled_models() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models_cache.json");
        let cache = Some(path.as_path());
        assert_eq!(choose(None, cache).await, crate::providers::codex_models());
        for id in ["one", "two"] {
            std::fs::write(
                &path,
                json!({"models":[{"slug":id,"visibility":"list"}]}).to_string(),
            )
            .unwrap();
            assert_eq!(choose(None, cache).await, vec![json!({"id":id,"name":id})]);
        }
        let live = Model {
            id: "live".into(),
            name: "Live".into(),
        };
        assert_eq!(
            choose(Some(vec![live]), cache).await,
            vec![json!({"id":"live","name":"Live"})]
        );
        std::fs::write(&path, "{").unwrap();
        assert_eq!(
            choose(Some(vec![]), cache).await,
            crate::providers::codex_models()
        );
        assert_eq!(choose(None, None).await, crate::providers::codex_models());
    }
}
