//! One page of `knowledge_files` list: the working copy's files in path order.
//!
//! A tool result is cut at 64 KiB. Listing every file of a 415-file project as one result
//! (about 69 KB) cut it in the middle, and Chief saw 196 files with no way to reach the
//! rest. A page holds at most `MAX_LIMIT` files and `PAGE_BYTES` of entries, and names the
//! cursor for the next page, so every file stays reachable and the result is always whole.
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Files in a page when the caller names no limit.
pub(crate) const DEFAULT_LIMIT: usize = 100;
/// Most files one page may hold.
pub(crate) const MAX_LIMIT: usize = 200;
/// Most bytes of entries in one page: well inside the 64 KiB tool result, with room for
/// the folders and guidance.
const PAGE_BYTES: usize = 40 * 1024;

/// A file of the working copy, as the list reports it.
pub(crate) struct Entry<'a> {
    pub id: &'a str,
    pub path: &'a str,
    pub bytes: usize,
}

/// Which files the caller asks for.
pub(crate) struct Request<'a> {
    pub prefix: Option<&'a str>,
    pub after: Option<&'a str>,
    pub limit: Option<usize>,
}

/// The page of `entries` that `request` selects, with `total`, per-folder counts, `next`
/// and guidance on how to reach the rest.
pub(crate) fn page(entries: &[Entry<'_>], request: &Request<'_>) -> Value {
    let prefix = request.prefix.unwrap_or("");
    let mut matching: Vec<&Entry<'_>> = entries
        .iter()
        .filter(|entry| entry.path.starts_with(prefix))
        .collect();
    matching.sort_by(|a, b| a.path.cmp(b.path));
    let mut folders: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &matching {
        *folders.entry(folder(entry.path)).or_default() += 1;
    }
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let rest: Vec<&&Entry<'_>> = matching
        .iter()
        .filter(|entry| request.after.is_none_or(|after| entry.path > after))
        .collect();
    let (mut files, mut used) = (Vec::new(), 0);
    for entry in rest.iter().take(limit) {
        let item = json!({"id": entry.id, "path": entry.path, "bytes": entry.bytes});
        let size = item.to_string().len();
        if !files.is_empty() && used + size > PAGE_BYTES {
            break;
        }
        used += size;
        files.push(item);
    }
    let remaining = rest.len() - files.len();
    let next = (remaining > 0)
        .then(|| files.last().and_then(|file| file["path"].as_str()))
        .flatten();
    json!({
        "total": matching.len(),
        "returned": files.len(),
        "remaining": remaining,
        "next": next,
        "folders": folders
            .into_iter()
            .map(|(folder, files)| json!({"folder": folder, "files": files}))
            .collect::<Vec<_>>(),
        "files": files,
        "guidance": guidance(next, remaining, request.prefix),
    })
}

/// The top folder of `path`, with its slash, or "" for a file at the root.
fn folder(path: &str) -> String {
    path.split_once('/')
        .map_or_else(String::new, |(top, _)| format!("{top}/"))
}

fn guidance(next: Option<&str>, remaining: usize, prefix: Option<&str>) -> String {
    let disk = "Every file is also on disk: published/ holds the published revision and \
                drafts/ your working tree, under /workspace/knowledge for the file tools and \
                knowledge/ (also ~/knowledge) in bash; see MAP.md.";
    match next {
        Some(next) => {
            let filter = prefix.map_or_else(String::new, |p| format!(", prefix \"{p}\""));
            format!(
                "{remaining} more files. Call list again with after \"{next}\"{filter} for \
                 the next page, or narrow it with prefix (a folder from folders). {disk}"
            )
        }
        None => format!("This is every matching file. {disk}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(paths: &[String]) -> Vec<Entry<'_>> {
        paths
            .iter()
            .map(|path| Entry {
                id: "00000000-0000-0000-0000-000000000000",
                path,
                bytes: 4500,
            })
            .collect()
    }

    fn seed(count: usize) -> Vec<String> {
        let mut paths: Vec<String> = (0..count)
            .map(|i| format!("notes/seed/doc-{i:04}.md"))
            .collect();
        paths.extend(["vocabulary/brief.md".into(), "decisions/a.md".into()]);
        paths
    }

    fn request<'a>(
        prefix: Option<&'a str>,
        after: Option<&'a str>,
        limit: Option<usize>,
    ) -> Request<'a> {
        Request {
            prefix,
            after,
            limit,
        }
    }

    /// Foundry's project had 434 files; one list of them all was cut at 64 KiB.
    #[test]
    fn every_file_is_reached_page_by_page_and_each_page_fits_a_tool_result() {
        let paths = seed(413);
        let entries = entries(&paths);
        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = page(&entries, &request(None, after.as_deref(), Some(MAX_LIMIT)));
            assert!(page.to_string().len() < 64 * 1024, "a page must fit");
            assert_eq!(page["total"], 415);
            for file in page["files"].as_array().unwrap() {
                seen.push(file["path"].as_str().unwrap().to_owned());
            }
            match page["next"].as_str() {
                Some(next) => {
                    assert!(page["guidance"].as_str().unwrap().contains(next));
                    after = Some(next.to_owned());
                }
                None => break,
            }
        }
        let mut expected = paths.clone();
        expected.sort();
        assert_eq!(seen, expected);
    }

    #[test]
    fn the_first_page_says_how_many_remain_and_counts_each_folder() {
        let paths = seed(413);
        let entries = entries(&paths);
        let page = page(&entries, &request(None, None, None));
        assert_eq!(page["returned"], DEFAULT_LIMIT);
        assert_eq!(page["remaining"], 415 - DEFAULT_LIMIT);
        assert_eq!(
            page["folders"],
            json!([
                {"folder": "decisions/", "files": 1},
                {"folder": "notes/", "files": 413},
                {"folder": "vocabulary/", "files": 1},
            ])
        );
        assert!(
            page["guidance"]
                .as_str()
                .unwrap()
                .starts_with("315 more files")
        );
    }

    #[test]
    fn a_prefix_keeps_one_folder_and_the_last_page_says_it_is_complete() {
        let paths = seed(3);
        let entries = entries(&paths);
        let page = page(&entries, &request(Some("vocabulary/"), None, None));
        assert_eq!(page["total"], 1);
        assert_eq!(page["files"][0]["path"], "vocabulary/brief.md");
        assert_eq!(page["next"], Value::Null);
        assert!(
            page["guidance"]
                .as_str()
                .unwrap()
                .starts_with("This is every")
        );
    }

    #[test]
    fn long_paths_end_a_page_at_its_byte_budget() {
        let paths: Vec<String> = (0..200)
            .map(|i| format!("notes/{}/{i:04}.md", "deep".repeat(60)))
            .collect();
        let entries = entries(&paths);
        let page = page(&entries, &request(None, None, Some(MAX_LIMIT)));
        let returned = page["returned"].as_u64().unwrap() as usize;
        assert!(returned < 200 && returned > 0);
        assert!(page["next"].is_string());
        assert!(page.to_string().len() < 64 * 1024);
    }

    #[test]
    fn a_limit_is_kept_between_one_and_the_maximum() {
        let paths = seed(300);
        let entries = entries(&paths);
        assert_eq!(page(&entries, &request(None, None, Some(0)))["returned"], 1);
        assert_eq!(
            page(&entries, &request(None, None, Some(10_000)))["returned"],
            MAX_LIMIT
        );
    }
}
