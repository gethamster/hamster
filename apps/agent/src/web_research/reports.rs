//! Completed search receipts run off the answer path. A fetch joins in-flight
//! receipts for its authenticated scope before Studio checks URL provenance.
use crate::client::StudioClient;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

type Scope = (String, String, String, String, Option<String>);
type Pending = BTreeMap<Uuid, (Scope, watch::Receiver<()>)>;
// Bound both retained metadata and concurrent callbacks, including during an outage.
const MAX_PENDING: usize = 64;
const REPORT_TIMEOUT: Duration = Duration::from_secs(5);

fn pending() -> &'static Mutex<Pending> {
    static PENDING: OnceLock<Mutex<Pending>> = OnceLock::new();
    PENDING.get_or_init(Mutex::default)
}

pub(super) fn completed(client: StudioClient, result: &Value) {
    let search_id = Uuid::new_v4();
    let payload =
        json!({"searchId":search_id,"urls":urls(result["content"].as_str().unwrap_or_default())});
    enqueue(client.telemetry_scope_key(), search_id, async move {
        // One retry, with the same receipt identity, covers a lost response without
        // counting a search twice. Never wait through Studio's availability loop.
        for attempt in 0..2 {
            match client.execute("web.search.report", payload.clone()).await {
                Ok(_) => return true,
                Err(error)
                    if error
                        .downcast_ref::<crate::client::CapabilityError>()
                        .is_some_and(|e| e.status.is_client_error()) =>
                {
                    return false;
                }
                Err(_) if attempt == 0 => continue,
                Err(_) => return false,
            }
        }
        false
    });
}

fn enqueue(scope: Scope, search_id: Uuid, report: impl Future<Output = bool> + Send + 'static) {
    let (done, receiver) = watch::channel(());
    {
        let mut pending = pending().lock().expect("search reports lock poisoned");
        pending.retain(|_, (_, receiver)| receiver.has_changed().is_ok());
        if pending.len() >= MAX_PENDING {
            tracing::warn!("Completed search report queue is full");
            return;
        }
        pending.insert(search_id, (scope, receiver));
    }
    tokio::spawn(async move {
        let recorded = tokio::time::timeout(REPORT_TIMEOUT, report)
            .await
            .unwrap_or(false);
        if !recorded {
            tracing::warn!(%search_id, "Completed search report was not recorded");
        }
        pending()
            .lock()
            .expect("search reports lock poisoned")
            .remove(&search_id);
        // Dropping the sender also releases fetches if this task is cancelled.
        let _ = done.send(());
    });
}

pub(super) async fn wait(client: &StudioClient) {
    wait_for_scope(&client.telemetry_scope_key()).await;
}

async fn wait_for_scope(scope: &Scope) {
    let receivers: Vec<_> = pending()
        .lock()
        .expect("search reports lock poisoned")
        .values()
        .filter(|(key, _)| key == scope)
        .map(|(_, receiver)| receiver.clone())
        .collect();
    futures::future::join_all(receivers.into_iter().map(|mut receiver| async move {
        let _ = receiver.changed().await;
    }))
    .await;
}

// Read only the completed search's evidence, never the member query or arbitrary
// conversation text. Match Studio's HTTPS normalization and the provider's ten results.
fn urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut consumed = 0;
    for (start, _) in text.match_indices("https://") {
        if start < consumed {
            continue;
        }
        consumed = start
            + text[start..]
                .find(|c: char| c.is_whitespace() || "<>\"'".contains(c))
                .unwrap_or(text.len() - start);
        let raw = text[start..]
            .split(|c: char| c.is_whitespace() || "<>\"'".contains(c))
            .next()
            .unwrap_or_default()
            .trim_end_matches([')', ']', '}', ',', '.', ';']);
        if raw.len() > 8192 {
            continue;
        }
        let Ok(mut url) = url::Url::parse(raw) else {
            continue;
        };
        if url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port_or_known_default() != Some(443)
        {
            continue;
        }
        url.set_fragment(None);
        let url = url.to_string();
        // Percent encoding can make the wire URL longer than the provider text.
        if url.len() > 8192 {
            continue;
        }
        if !urls.contains(&url) {
            urls.push(url);
        }
        if urls.len() == 10 {
            break;
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_urls_are_bounded_and_canonical() {
        assert_eq!(
            urls(&format!(
                "https://[bad https://example.com/{} https://valid.example/",
                "é".repeat(2000)
            )),
            ["https://valid.example/"]
        );
        assert_eq!(
            urls("https://example.com/?next=https://unrelated.example/path"),
            ["https://example.com/?next=https://unrelated.example/path"]
        );
        assert_eq!(
            urls(
                "[Rust](https://blog.rust-lang.org/2026/11/27/Rust-1.100.1/) https://blog.rust-lang.org/2026/11/27/Rust-1.100.1/#part http://bad.example/ https://user:pass@bad.example/ https://bad.example:444/"
            ),
            ["https://blog.rust-lang.org/2026/11/27/Rust-1.100.1/"]
        );
        assert_eq!(
            urls(
                &(0..30)
                    .map(|i| format!("https://example.com/{i} "))
                    .collect::<String>()
            )
            .len(),
            10
        );
    }

    #[tokio::test]
    async fn answer_does_not_wait_but_same_scope_fetch_does() {
        let scope = (
            "org".into(),
            Uuid::new_v4().to_string(),
            "actor".into(),
            "session".into(),
            None,
        );
        let (release, blocked) = tokio::sync::oneshot::channel();
        let start = std::time::Instant::now();
        enqueue(scope.clone(), Uuid::new_v4(), async move {
            blocked.await.unwrap();
            true
        });
        assert!(start.elapsed() < Duration::from_millis(100));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), wait_for_scope(&scope))
                .await
                .is_err()
        );
        let other = (
            "other-org".into(),
            scope.1.clone(),
            scope.2.clone(),
            scope.3.clone(),
            None,
        );
        tokio::time::timeout(Duration::from_millis(30), wait_for_scope(&other))
            .await
            .unwrap();
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), wait_for_scope(&scope))
            .await
            .unwrap();
        println!(
            "Search receipt enqueue returned before report release; same-scope fetch waited; unrelated scope did not wait"
        );
    }
}
