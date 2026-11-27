//! Reads one published knowledge revision from Studio page by page.
//!
//! A Studio callback reply from a sandbox is at most 2 MiB. A project corpus of about
//! 1.9 MB of documents no longer fits in one `knowledge.read` reply, and the relay then
//! drops the reply, so the call waits 40 seconds and fails. The paged form keeps each
//! reply small. A Studio from before paged reads refuses the page form as an invalid
//! read; the whole revision is then read in one reply, as before.
use crate::client::{CapabilityError, StudioClient};
use anyhow::ensure;
use serde_json::{Value, json};
use std::future::Future;

/// The files published at `revision` (the head when `None`), with the revision read.
pub(crate) async fn read_published(
    client: &StudioClient,
    revision: Option<&str>,
) -> anyhow::Result<Value> {
    read_pages(revision, |arguments| {
        client.execute("knowledge.read", arguments)
    })
    .await
}

async fn read_pages<F, Fut>(revision: Option<&str>, read: F) -> anyhow::Result<Value>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    let first = match read(json!({"revision": revision, "page": {"after": null}})).await {
        Err(error) if refuses_page_form(&error) => {
            return read(json!({"revision": revision})).await;
        }
        result => result?,
    };
    let pinned = first["revision"].clone();
    let mut files = page_files(&first);
    let mut next = first["next"].as_str().map(str::to_owned);
    // A revision holds any number of documents, so pages are read until Studio names no
    // next one; each page must move forward, so a repeated cursor cannot loop.
    let mut previous: Option<String> = None;
    while let Some(after) = next {
        ensure!(
            previous
                .as_deref()
                .is_none_or(|previous| after.as_str() > previous),
            "Published knowledge pages did not move forward; read it again"
        );
        let page = read(json!({"revision": pinned, "page": {"after": after}})).await?;
        ensure!(
            page["revision"] == pinned,
            "Published knowledge changed while it was read; read it again"
        );
        files.extend(page_files(&page));
        next = page["next"].as_str().map(str::to_owned);
        previous = Some(after);
    }
    Ok(json!({
        "revision": pinned,
        "parentRevision": first["parentRevision"],
        "files": files,
    }))
}

fn page_files(page: &Value) -> Vec<Value> {
    page["files"].as_array().cloned().unwrap_or_default()
}

/// A Studio without paged reads rejects the unknown `page` field as an invalid read.
fn refuses_page_form(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CapabilityError>()
        .is_some_and(|refused| refused.status == reqwest::StatusCode::BAD_REQUEST)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn invalid_read() -> anyhow::Error {
        CapabilityError {
            capability: "knowledge.read".into(),
            status: reqwest::StatusCode::BAD_REQUEST,
            message: "Invalid knowledge read.".into(),
            code: None,
            retryable: None,
        }
        .into()
    }

    /// A Studio with paged reads over `files`, two documents to a page.
    fn paged(calls: &Mutex<Vec<Value>>, arguments: Value) -> anyhow::Result<Value> {
        calls.lock().unwrap().push(arguments.clone());
        let files = ["a.md", "b.md", "c.md", "d.md", "e.md"];
        let after = arguments["page"]["after"].as_str();
        let rest: Vec<&str> = files
            .iter()
            .copied()
            .filter(|path| after.is_none_or(|after| *path > after))
            .collect();
        let page: Vec<Value> = rest.iter().take(2).map(|p| json!({"path": p})).collect();
        let next = (rest.len() > 2).then(|| rest[1]);
        Ok(json!({"revision": "r1", "parentRevision": "r0", "files": page, "next": next}))
    }

    #[tokio::test]
    async fn every_page_of_one_revision_is_read() {
        let calls = Mutex::new(Vec::new());
        let read = read_pages(None, |arguments| {
            let result = paged(&calls, arguments);
            async move { result }
        })
        .await
        .unwrap();
        let paths: Vec<&str> = read["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, ["a.md", "b.md", "c.md", "d.md", "e.md"]);
        assert_eq!(read["revision"], "r1");
        assert_eq!(read["parentRevision"], "r0");
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0]["revision"], Value::Null);
        // Later pages pin the revision of the first one.
        assert_eq!(
            calls[1],
            json!({"revision": "r1", "page": {"after": "b.md"}})
        );
        assert_eq!(
            calls[2],
            json!({"revision": "r1", "page": {"after": "d.md"}})
        );
    }

    #[tokio::test]
    async fn a_studio_without_pages_is_read_in_one_reply() {
        let calls = Mutex::new(Vec::new());
        let read = read_pages(Some("r1"), |arguments| {
            calls.lock().unwrap().push(arguments.clone());
            let result = if arguments.get("page").is_some() {
                Err(invalid_read())
            } else {
                Ok(json!({"revision": "r1", "files": [{"path": "a.md"}]}))
            };
            async move { result }
        })
        .await
        .unwrap();
        assert_eq!(read["files"].as_array().unwrap().len(), 1);
        assert_eq!(calls.lock().unwrap()[1], json!({"revision": "r1"}));
    }

    #[tokio::test]
    async fn a_revision_that_changes_between_pages_fails() {
        let calls = Mutex::new(0);
        let error = read_pages(None, |_| {
            let mut n = calls.lock().unwrap();
            *n += 1;
            let result = Ok(if *n == 1 {
                json!({"revision": "r1", "files": [], "next": "a.md"})
            } else {
                json!({"revision": "r2", "files": [], "next": null})
            });
            async move { result }
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("changed while it was read"));
    }

    #[tokio::test]
    async fn other_failures_are_not_retried_in_the_old_form() {
        let calls = Mutex::new(0);
        let error = read_pages(None, |_| {
            *calls.lock().unwrap() += 1;
            let result: anyhow::Result<Value> = Err(anyhow::anyhow!("Studio unavailable"));
            async move { result }
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("unavailable"));
        assert_eq!(*calls.lock().unwrap(), 1);
    }
}
