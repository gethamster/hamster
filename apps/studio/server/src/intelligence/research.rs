//! Read-only access to connected repositories and operator-approved sources.
mod connected;
#[cfg(test)]
mod connected_smoke;
mod public;
mod repository;
pub(super) use connected::revalidate;

use super::{ExecutionContext, knowledge};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const MAX_SOURCE_BYTES: usize = 256 * 1024;
pub(super) const MAX_SEARCH_QUERY_BYTES: usize = 1024;
pub(super) const MAX_READ_FILE_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_READ_SLICE_BYTES: usize = 128 * 1024;

const OVERSIZED_FILE: &str = "File exceeds the 16 MiB text read limit. Use research_search to inspect specific matches instead.";
const BINARY_FILE: &str =
    "File contains binary data, not UTF-8 text. Skip this file or read a text file instead.";
const NON_UTF8_FILE: &str = "File is not UTF-8 text. Skip this file or read a text file instead.";
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    id: String,
    label: String,
    organization_id: Uuid,
    resource_id: Uuid,
    #[serde(flatten)]
    location: Location,
}
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Location {
    Public {
        #[serde(rename = "baseUrl")]
        base_url: String,
    },
    Repository {
        root: String,
        files: Vec<String>,
    },
}
fn unavailable() -> AppError {
    AppError::Unavailable("Research source is not configured or is unavailable.".into())
}
/// Files of the operator-approved repository sources attached to one project, for
/// vocabulary bootstrap: a team that keeps its glossary as code gets it read as
/// high-trust evidence. Content never supplies authority; it is evidence only.
pub(crate) fn project_repository_files(org: Uuid, project: Uuid) -> Vec<(String, String)> {
    let Ok(sources) = configured() else {
        return Vec::new();
    };
    sources
        .iter()
        .filter(|s| s.organization_id == org && s.resource_id == project)
        .filter_map(|s| match &s.location {
            Location::Repository { root, files } => {
                repository::read_all(root, files).ok().map(|read| {
                    read.into_iter()
                        .map(|(f, c)| (format!("research:{}/{f}", s.id), c))
                        .collect::<Vec<_>>()
                })
            }
            Location::Public { .. } => None,
        })
        .flatten()
        .collect()
}

fn configured() -> AppResult<Vec<Source>> {
    let raw = studio_core::env::var("STUDIO_RESEARCH_SOURCES_JSON").unwrap_or_else(|_| "[]".into());
    if raw.len() > 128 * 1024 {
        return Err(unavailable());
    }
    let sources: Vec<Source> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
    let mut ids = std::collections::BTreeSet::new();
    if sources.len() > 64
        || sources.iter().any(|s| {
            s.id.is_empty()
                || s.id.len() > 64
                || !s
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || s.label.is_empty()
                || s.label.len() > 160
                || !ids.insert((s.organization_id, s.id.clone()))
        })
    {
        return Err(unavailable());
    }
    for source in &sources {
        match &source.location {
            Location::Public { base_url } => {
                public::approved_url(base_url, "")?;
            }
            Location::Repository { root, files } => {
                if !std::path::Path::new(root).is_absolute()
                    || root.len() > 4096
                    || files.is_empty()
                    || files.len() > 128
                {
                    return Err(unavailable());
                }
                for file in files {
                    repository::relative(file)?;
                }
            }
        }
    }
    Ok(sources)
}
async fn authorized(state: &AppState, ctx: &ExecutionContext, source: &Source) -> AppResult<()> {
    if source.organization_id != ctx.organization_id {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    knowledge::guard_read(state, &mut tx, ctx, source.resource_id, true).await?;
    tx.commit().await?;
    Ok(())
}
fn argument<'a>(args: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max)
        .ok_or_else(|| AppError::Invalid(format!("Invalid research {key}.")))
}
/// Lines a read returns when the caller names no count, and the most one read returns.
/// A read stays in the agent's context for every later model call, so the agent reads the
/// part it needs (a search result's line, a function) and asks for the next part if it needs more.
const READ_DEFAULT_LINES: usize = 200;
const READ_MAX_LINES: usize = 500;

/// The 1-based first line and line count of a read. Values out of range are brought into range.
fn read_window(args: &Value) -> (usize, usize) {
    let number = |key: &str| args[key].as_u64().map(|n| n.min(u32::MAX as u64) as usize);
    (
        number("startLine").unwrap_or(1).max(1),
        number("lineCount")
            .unwrap_or(READ_DEFAULT_LINES)
            .clamp(1, READ_MAX_LINES),
    )
}

/// Streams a UTF-8 file in chunks, computing the full-file SHA-256 and exact `str::lines()`
/// count while retaining only the requested `(startLine, lineCount)` window up to
/// `max_slice_bytes`. Rejects NUL bytes, non-UTF-8 sequences, and files larger than
/// `max_file_bytes` without buffering the whole file in memory.
pub(super) struct WindowedUtf8Reader {
    start: usize,
    count: usize,
    max_file_bytes: usize,
    max_slice_bytes: usize,
    total_bytes: usize,
    hasher: Sha256,
    utf8_carry: [u8; 4],
    utf8_carry_len: usize,
    total_lines: usize,
    in_line: bool,
    pending_cr: bool,
    collected: String,
    collected_lines: usize,
    line_buf: String,
    slice_done: bool,
    byte_truncated: bool,
}

impl WindowedUtf8Reader {
    pub(super) fn new(
        (start, count): (usize, usize),
        max_file_bytes: usize,
        max_slice_bytes: usize,
    ) -> Self {
        Self {
            start: start.max(1),
            count: count.max(1),
            max_file_bytes,
            max_slice_bytes,
            total_bytes: 0,
            hasher: Sha256::new(),
            utf8_carry: [0; 4],
            utf8_carry_len: 0,
            total_lines: 0,
            in_line: false,
            pending_cr: false,
            collected: String::new(),
            collected_lines: 0,
            line_buf: String::new(),
            slice_done: false,
            byte_truncated: false,
        }
    }

    pub(super) fn push(&mut self, chunk: &[u8]) -> AppResult<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        if chunk.contains(&0) {
            return Err(AppError::Invalid(BINARY_FILE.into()));
        }
        let next_total = self.total_bytes.saturating_add(chunk.len());
        if next_total > self.max_file_bytes {
            return Err(AppError::Invalid(OVERSIZED_FILE.into()));
        }
        self.total_bytes = next_total;
        self.hasher.update(chunk);

        let mut rest = chunk;
        if self.utf8_carry_len > 0 {
            while !rest.is_empty() && self.utf8_carry_len < self.utf8_carry.len() {
                self.utf8_carry[self.utf8_carry_len] = rest[0];
                self.utf8_carry_len += 1;
                rest = &rest[1..];
                match std::str::from_utf8(&self.utf8_carry[..self.utf8_carry_len]) {
                    Ok(text) => {
                        let carried = text.to_owned();
                        self.utf8_carry_len = 0;
                        self.process_str(&carried);
                        break;
                    }
                    Err(err) if err.error_len().is_some() => {
                        return Err(AppError::Invalid(NON_UTF8_FILE.into()));
                    }
                    Err(_) => {}
                }
            }
            if self.utf8_carry_len > 0 {
                return Ok(());
            }
        }

        match std::str::from_utf8(rest) {
            Ok(text) => self.process_str(text),
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0
                    && let Ok(text) = std::str::from_utf8(&rest[..valid])
                {
                    self.process_str(text);
                }
                if err.error_len().is_some() {
                    return Err(AppError::Invalid(NON_UTF8_FILE.into()));
                }
                let trailing = &rest[valid..];
                self.utf8_carry[..trailing.len()].copy_from_slice(trailing);
                self.utf8_carry_len = trailing.len();
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self, path: &str) -> AppResult<Value> {
        if self.utf8_carry_len > 0 {
            return Err(AppError::Invalid(NON_UTF8_FILE.into()));
        }
        if self.pending_cr {
            self.pending_cr = false;
            self.push_char('\r');
        }
        if self.in_line {
            self.finish_line();
        }
        let end = self.start - 1 + self.collected_lines;
        let version = format!("sha256:{}", hex::encode(self.hasher.finalize()));
        Ok(json!({
            "path": path,
            "content": self.collected,
            "startLine": self.start,
            "endLine": end,
            "totalLines": self.total_lines,
            "truncated": self.byte_truncated || end < self.total_lines,
            "version": version,
        }))
    }

    fn current_line_in_window(&self) -> bool {
        let line_no = self.total_lines + 1;
        line_no >= self.start && line_no.saturating_sub(self.start) < self.count
    }

    fn process_str(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '\r' => {
                    if self.pending_cr {
                        self.push_char('\r');
                    }
                    self.pending_cr = true;
                    self.in_line = true;
                }
                '\n' => {
                    self.pending_cr = false;
                    self.finish_line();
                    self.in_line = false;
                }
                other => {
                    if self.pending_cr {
                        self.pending_cr = false;
                        self.push_char('\r');
                    }
                    self.push_char(other);
                    self.in_line = true;
                }
            }
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.slice_done || !self.current_line_in_window() {
            return;
        }
        let sep = usize::from(self.collected_lines > 0);
        let projected = self.collected.len() + sep + self.line_buf.len() + ch.len_utf8();
        if projected > self.max_slice_bytes {
            if self.collected_lines == 0 {
                self.collected = std::mem::take(&mut self.line_buf);
                self.collected_lines = 1;
            } else {
                self.line_buf.clear();
            }
            self.byte_truncated = true;
            self.slice_done = true;
            return;
        }
        self.line_buf.push(ch);
    }

    fn finish_line(&mut self) {
        let in_window = self.current_line_in_window();
        self.total_lines += 1;
        if self.slice_done || !in_window {
            self.line_buf.clear();
            return;
        }
        let sep = usize::from(self.collected_lines > 0);
        let projected = self.collected.len() + sep + self.line_buf.len();
        if projected > self.max_slice_bytes {
            self.line_buf.clear();
            self.byte_truncated = true;
            self.slice_done = true;
            return;
        }
        if self.collected_lines > 0 {
            self.collected.push('\n');
        }
        self.collected.push_str(&self.line_buf);
        self.line_buf.clear();
        self.collected_lines += 1;
        if self.collected_lines == self.count {
            self.slice_done = true;
        }
    }
}

/// The requested lines of a file, with what the agent needs to read the rest: where the
/// part starts and ends, how long the file is, and whether lines follow. `version` is the
/// digest of the whole file, so a citation names the same file whichever part was read.
fn read_result(path: &str, content: &str, version: &str, (start, count): (usize, usize)) -> Value {
    let total = content.lines().count();
    let lines: Vec<&str> = content.lines().skip(start - 1).take(count).collect();
    let end = start - 1 + lines.len();
    json!({
        "path": path,
        "content": lines.join("\n"),
        "startLine": start,
        "endLine": end,
        "totalLines": total,
        "truncated": end < total,
        "version": version,
    })
}
fn version(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}
fn provenance(source: &Source) -> Value {
    json!({"sourceId":source.id,"sourceResourceId":source.resource_id,"label":source.label,"observedAt":chrono::Utc::now(),"untrustedContent":true})
}
/// Called by the ordinary authenticated intelligence capability router.
pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    let sources = configured()?;
    if capability == "research.list" {
        let args = super::projects::with_project_id(state, ctx, args).await?;
        let requested_project = match args.get("projectId").and_then(Value::as_str) {
            Some(raw) => Some(
                Uuid::parse_str(raw).map_err(|_| AppError::Invalid("Invalid projectId.".into()))?,
            ),
            None => None,
        };
        let (list_state, list_ctx, fallback_non_home) = if let Some(pid) = requested_project
            && Some(pid) != ctx.project_id
        {
            let allowed = super::projects::AllowedProjects::load(state, ctx).await?;
            if !allowed.contains(pid) {
                return Ok(json!({ "sources": [] }));
            }
            (
                allowed.state_for(state, pid)?,
                allowed.context_for(ctx, pid)?,
                allowed.fallback(),
            )
        } else {
            (state.clone(), ctx.clone(), false)
        };
        let mut result = connected::list(&list_state, &list_ctx, fallback_non_home).await?;
        for source in sources
            .iter()
            .filter(|s| s.organization_id == list_ctx.organization_id)
            .filter(|s| requested_project.is_none_or(|pid| s.resource_id == pid))
        {
            match authorized(&list_state, &list_ctx, source).await {
                Ok(()) => {
                    let mut item = json!({"id":source.id,"sourceResourceId":source.resource_id,"label":source.label});
                    match &source.location {
                        Location::Public { base_url } => {
                            item["kind"] = json!("public");
                            item["baseUrl"] = json!(base_url);
                        }
                        Location::Repository { files, .. } => {
                            item["kind"] = json!("repository");
                            item["paths"] = json!(files);
                        }
                    }
                    result.push(item);
                }
                Err(AppError::Forbidden | AppError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        if result.is_empty() {
            return Ok(json!({
                "sources": result,
                "nextStep": "No repository or research source is connected to this project yet. Call source_readiness so the Source card appears in chat and the person can connect a GitHub repository or create a Built-in Git repository."
            }));
        }
        return Ok(json!({"sources":result}));
    }
    let id = argument(&args, "sourceId", 128)?;
    if id.starts_with("repository:") {
        return connected::execute(state, ctx, id, capability, &args).await;
    }
    let source = sources
        .iter()
        .find(|s| s.organization_id == ctx.organization_id && s.id == id)
        .ok_or_else(|| {
            AppError::Invalid(
                "No research source has this `sourceId`. Call research_list and send the `id` of one of its sources exactly as it is there.".into(),
            )
        })?;
    authorized(state, ctx, source).await?;
    let mut result = match (&source.location, capability) {
        (Location::Public { base_url }, "research.fetch") => {
            let path = args["path"]
                .as_str()
                .filter(|s| s.len() <= 2048)
                .ok_or_else(|| AppError::Invalid("Invalid research path.".into()))?;
            public::fetch(base_url, path).await?
        }
        (Location::Repository { root, files }, "research.read" | "research.search") => {
            let root = root.clone();
            let files = files.clone();
            let search = capability == "research.search";
            let value = argument(
                &args,
                if search { "query" } else { "path" },
                if search { MAX_SEARCH_QUERY_BYTES } else { 2048 },
            )?
            .to_owned();
            let limit = args
                .get("limit")
                .map(|v| {
                    v.as_u64().filter(|n| (1..=20).contains(n)).ok_or_else(|| {
                        AppError::Invalid("Research result limit must be 1–20.".into())
                    })
                })
                .transpose()?
                .unwrap_or(10) as usize;
            let window = read_window(&args);
            tokio::task::spawn_blocking(move || {
                repository::read_or_search(&root, &files, &value, search, limit, window)
            })
            .await
            .map_err(|_| unavailable())??
        }
        _ => {
            return Err(AppError::Invalid(
                "This source does not support the requested research operation.".into(),
            ));
        }
    };
    // Recheck current actor and all recipients after IO and before releasing any text.
    authorized(state, ctx, source).await?;
    result["provenance"] = provenance(source);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_read_returns_the_requested_lines_and_where_the_rest_is() {
        let file: String = (1..=450).map(|n| format!("line {n}\n")).collect();
        let first = read_result("a.rs", &file, "sha256:v", read_window(&json!({})));
        assert_eq!(first["startLine"], 1);
        assert_eq!(first["endLine"], READ_DEFAULT_LINES);
        assert_eq!(first["totalLines"], 450);
        assert_eq!(first["truncated"], true);
        assert!(first["content"].as_str().unwrap().ends_with("line 200"));
        let part = read_result(
            "a.rs",
            &file,
            "sha256:v",
            read_window(&json!({"startLine": 440, "lineCount": 50})),
        );
        assert_eq!(part["content"].as_str().unwrap().lines().count(), 11);
        assert_eq!(
            (&part["startLine"], &part["endLine"]),
            (&json!(440), &json!(450))
        );
        assert_eq!(part["truncated"], false);
        assert_eq!(part["version"], "sha256:v");
        // Out-of-range values are brought into range, never refused.
        assert_eq!(
            read_window(&json!({"startLine": 0, "lineCount": 9_000})),
            (1, READ_MAX_LINES)
        );
        let past = read_result(
            "a.rs",
            &file,
            "sha256:v",
            read_window(&json!({"startLine": 900})),
        );
        assert_eq!(past["content"], "");
        assert_eq!(past["totalLines"], 450);
        assert_eq!(past["truncated"], false);
    }
    #[test]
    fn configured_sources_bind_content_to_existing_acl_resources() {
        let org = Uuid::new_v4();
        let resource = Uuid::new_v4();
        let source:Source=serde_json::from_value(json!({"id":"docs","label":"Approved docs","organizationId":org,"resourceId":resource,"kind":"public","baseUrl":"https://example.com/docs/"})).unwrap();
        assert_eq!(source.organization_id, org);
        assert_eq!(source.resource_id, resource);
        assert!(matches!(source.location, Location::Public { .. }));
        let p = provenance(&source);
        assert_eq!(p["sourceResourceId"], resource.to_string());
        assert!(p.get("root").is_none());
        assert_eq!(p["untrustedContent"], true);
        assert_ne!(version(b"first"), version(b"second"));
    }

    #[test]
    fn windowed_utf8_reader_matches_read_result_across_chunk_boundaries() {
        let samples = [
            "",
            "\n",
            "single line without newline",
            "line 1\nline 2\nline 3\n",
            "crlf 1\r\ncrlf 2\r\n",
            "bare\rcr\r\nsecond\r\r\nend\r",
            "emoji 🦀 café — line 1\n日本語 line 2\nplain line 3\n",
        ];
        for sample in samples {
            let digest = version(sample.as_bytes());
            for window in [(1, 200), (1, 1), (2, 2), (10, 5)] {
                let expected = read_result("f.rs", sample, &digest, window);
                for chunk_size in [1, 2, 3, 7, 64] {
                    let mut reader =
                        WindowedUtf8Reader::new(window, MAX_READ_FILE_BYTES, MAX_READ_SLICE_BYTES);
                    for chunk in sample.as_bytes().chunks(chunk_size) {
                        reader.push(chunk).unwrap();
                    }
                    let actual = reader.finish("f.rs").unwrap();
                    assert_eq!(
                        actual, expected,
                        "mismatch for sample={sample:?} window={window:?} chunk_size={chunk_size}"
                    );
                }
            }
        }
    }

    #[test]
    fn windowed_utf8_reader_enforces_slice_and_file_caps_and_utf8() {
        // Multi-line slice byte cap stops cleanly on a line boundary.
        let mut r = WindowedUtf8Reader::new((1, 10), 1024, 10);
        r.push(b"abcde\nfghij\nklmno\n").unwrap();
        let res = r.finish("a.rs").unwrap();
        assert_eq!(res["content"], "abcde");
        assert_eq!(res["startLine"], 1);
        assert_eq!(res["endLine"], 1);
        assert_eq!(res["totalLines"], 3);
        assert_eq!(res["truncated"], true);

        // Empty line right after exact byte-cap boundary does not overflow.
        let mut r = WindowedUtf8Reader::new((1, 10), 1024, 10);
        r.push(b"abcdefghij\n\n").unwrap();
        let res = r.finish("a.rs").unwrap();
        assert_eq!(res["content"], "abcdefghij");
        assert_eq!(res["endLine"], 1);
        assert_eq!(res["totalLines"], 2);
        assert_eq!(res["truncated"], true);

        // Single oversized line truncates cleanly at a UTF-8 char boundary and marks truncated.
        let mut r = WindowedUtf8Reader::new((1, 10), 1024, 5);
        r.push("a🦀b".as_bytes()).unwrap(); // 'a' (1) + '🦀' (4) = 5 bytes, 'b' overflows
        let res = r.finish("a.rs").unwrap();
        assert_eq!(res["content"], "a🦀");
        assert_eq!(res["endLine"], 1);
        assert_eq!(res["totalLines"], 1);
        assert_eq!(res["truncated"], true);

        // Binary NUL byte rejected with actionable message.
        let mut r = WindowedUtf8Reader::new((1, 10), 1024, 1024);
        let err = r.push(b"abc\0def").unwrap_err();
        assert!(matches!(err, AppError::Invalid(m) if m.contains("binary")));

        // Invalid UTF-8 mid-stream and truncated UTF-8 at EOF rejected.
        let mut r = WindowedUtf8Reader::new((1, 10), 1024, 1024);
        assert!(matches!(r.push(&[0xff, 0xfe]), Err(AppError::Invalid(m)) if m.contains("UTF-8")));
        let mut r = WindowedUtf8Reader::new((1, 10), 1024, 1024);
        r.push(&[0xf0, 0x9f]).unwrap();
        assert!(matches!(r.finish("a.rs"), Err(AppError::Invalid(m)) if m.contains("UTF-8")));

        // Oversized file > max_file_bytes rejected with actionable message.
        let mut r = WindowedUtf8Reader::new((1, 10), 8, 1024);
        let err = r.push(b"123456789").unwrap_err();
        assert!(matches!(err, AppError::Invalid(m) if m.contains("16 MiB")));
    }
}
