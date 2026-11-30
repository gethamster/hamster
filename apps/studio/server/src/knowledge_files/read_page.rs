//! `knowledge.read` one page at a time.
//!
//! A sandbox callback reply is at most 2 MiB, and Studio's JSON body is escaped again
//! inside the relay's envelope. A project corpus of about 1.9 MB of documents no longer
//! fits in one reply, so the agent reads a revision in pages of bounded size: it pins the
//! revision of the first page and asks for the files after the last path it received.
use super::{AppResult, Authority, ManifestFile, Storage, authorize, manifest_at, readable_files};
use crate::AppState;
use futures::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Most document bytes in one page. Escaping can about double them on the way to the
/// sandbox, which keeps a page well inside the 2 MiB callback limit.
const PAGE_BYTES: usize = 512 * 1024;

/// The page form of a read: the files whose path sorts after `after`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    after: Option<String>,
}

/// One page of the files published at `revision` (the head when absent), ordered by path.
/// `next` is the cursor for the following page, or null on the last page.
pub(super) async fn read(
    state: &AppState,
    grant: &Authority<'_>,
    revision: Option<Uuid>,
    page: Page,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "read").await?;
    let (revision, manifest) = manifest_at(state, grant.project_id, revision, storage).await?;
    let candidates = after(manifest.files, page.after.as_deref());
    let (files, next) = take(state, grant, candidates, storage).await?;
    let visible = readable_files(state, grant, files.iter().map(|file| file.0).collect()).await?;
    authorize(state, grant, "read").await?;
    if files.iter().any(|file| !visible.contains(&file.0)) {
        return Err(crate::error::AppError::Forbidden);
    }
    let files: Vec<Value> = files
        .into_iter()
        .map(|(id, path, content, object)| {
            json!({"id":id,"path":path,"content":content,"object":object})
        })
        .collect();
    Ok(json!({
        "revision": revision,
        "parentRevision": manifest.parent_revision,
        "files": files,
        "next": next,
    }))
}

/// The manifest's files after the cursor, ordered by path.
fn after(mut files: Vec<ManifestFile>, cursor: Option<&str>) -> Vec<ManifestFile> {
    files.retain(|file| cursor.is_none_or(|cursor| file.path.as_str() > cursor));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Whether a document of `size` bytes joins a page that already holds `taken` files of
/// `used` bytes. A page always holds at least one document.
fn fits(taken: usize, used: usize, size: usize) -> bool {
    taken == 0 || used.saturating_add(size) <= PAGE_BYTES
}

type Taken = Vec<(Uuid, String, String, super::storage::ObjectRef)>;

/// Reads documents in order until the page is full. The cursor is the last path taken.
async fn take(
    state: &AppState,
    grant: &Authority<'_>,
    files: Vec<ManifestFile>,
    storage: &Storage,
) -> AppResult<(Taken, Option<String>)> {
    let mut taken: Taken = Vec::new();
    let mut used = 0;
    let mut remaining = files.into_iter();
    while remaining.len() > 0 {
        let mut batch: Vec<_> = remaining.by_ref().take(64).collect();
        let visible =
            readable_files(state, grant, batch.iter().map(|file| file.id).collect()).await?;
        batch.retain(|file| visible.contains(&file.id));
        let mut contents = futures::stream::iter(batch)
            .map(|file| async move {
                let bytes = storage.read(&file.object).await?;
                let content = String::from_utf8(bytes).map_err(anyhow::Error::from)?;
                Ok::<_, crate::error::AppError>((file, content))
            })
            .buffered(8);
        while let Some((file, content)) = contents.try_next().await? {
            if !fits(taken.len(), used, content.len()) {
                let cursor = taken.last().map(|file| file.1.clone());
                return Ok((taken, cursor));
            }
            used += content.len();
            taken.push((file.id, file.path, content, file.object));
        }
    }
    Ok((taken, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> ManifestFile {
        ManifestFile {
            id: Uuid::new_v4(),
            path: path.into(),
            object: serde_json::from_value(json!({
                "store": "memory", "key": path, "version": "1", "sha256": "0"
            }))
            .unwrap(),
        }
    }

    #[test]
    fn a_page_starts_after_the_cursor_in_path_order() {
        let files = vec![file("b.md"), file("a.md"), file("c/d.md"), file("c.md")];
        let paths = |files: Vec<ManifestFile>| -> Vec<String> {
            files.into_iter().map(|f| f.path).collect()
        };
        assert_eq!(
            paths(after(files, None)),
            ["a.md", "b.md", "c.md", "c/d.md"]
        );
        let files = vec![file("b.md"), file("a.md"), file("c/d.md"), file("c.md")];
        assert_eq!(paths(after(files, Some("b.md"))), ["c.md", "c/d.md"]);
    }

    #[test]
    fn a_page_holds_at_least_one_document_and_stops_at_its_budget() {
        assert!(fits(0, 0, PAGE_BYTES * 3));
        assert!(fits(3, PAGE_BYTES - 10, 10));
        assert!(!fits(3, PAGE_BYTES - 10, 11));
    }

    #[test]
    fn the_page_form_is_optional_and_strict() {
        let page: Page = serde_json::from_value(json!({"after": null})).unwrap();
        assert!(page.after.is_none());
        assert!(serde_json::from_value::<Page>(json!({"cursor": "a"})).is_err());
    }
}
