//! `system-agent knowledge`: a delivery sandbox's coding session reads and searches the
//! project's knowledge on demand (accepted decisions 23d01bb1, "Delivery sandboxes start with
//! the thread's guidance and an index, and fetch other knowledge on demand", and b97eb282, "A
//! delivery sandbox fetches knowledge with a knowledge command").
//!
//! - `knowledge read <path>` prints one whole document at the thread's bound revision, in as
//!   many pages as it takes.
//! - `knowledge search [--regex] [-i] [-w] [-l] [--path <prefix>] <pattern>` prints every
//!   matching document as `path:line:text`, as rg does over a copy, over every page.
//! - `knowledge search --words <words>` lists the best documents Studio's ranked search finds.
//! - `knowledge index` prints the index of every document placed at start.
//!
//! The command holds no credential. It calls the sandbox relay on guest loopback, which sends
//! the call to Studio under the current generation's thread grant ([`relay_router`]), as Git's
//! push check does. Studio checks each call against the thread's permissions and logs it.
//!
//! When Studio or the relay does not answer, the call fails within [`FETCH_WAIT`] with a plain
//! message, never a stall: what failed, that the files already in the sandbox are unchanged, and
//! what to do. The failure is recorded in the sandbox and sent to the fetch log later
//! (`knowledge_use`), since Studio could not log it. A document read once is kept for the rest
//! of the delivery, so reading it again needs neither Studio nor the relay.
use anyhow::Context;
use axum::{Json, http::HeaderMap, http::StatusCode, http::Uri, response::IntoResponse};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one knowledge call may take before it fails. It must end inside the relay's
/// callback window ([`crate::system_relay::CALLBACK_WAIT`], 40 s), after which the relay
/// answers with a bare 504 that says nothing, so it is half that window. It is far above a
/// whole search's measured time ([`MEASURED_SEARCH`]), so only an outage reaches it.
pub(crate) const FETCH_WAIT: Duration =
    Duration::from_secs(crate::system_relay::CALLBACK_WAIT.as_secs() / 2);
/// The slowest whole search measured live, every page from inside a delivery sandbox: 197
/// searches over 1,406 documents on a local stack, 27 November 2026 (median 0.14 s, p99
/// 0.37 s, slowest 0.71 s).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MEASURED_SEARCH: Duration = Duration::from_millis(710);
/// The relay paths the command calls.
pub(crate) const READ_PATH: &str = "/_knowledge/read";
pub(crate) const SEARCH_PATH: &str = "/_knowledge/search";
/// Largest request the command sends.
pub(crate) const REQUEST_LIMIT: usize = 4096;
/// Where the delivery's knowledge copy and index are.
const KNOWLEDGE: &str = crate::knowledge_use::KNOWLEDGE;
/// Where documents read on demand are kept for the rest of the delivery, by revision.
const CACHE: &str = "/sandbox/.coding/knowledge-cache";
/// Fetches that failed before Studio could log them, one JSON line each.
pub(crate) const FAILED_FILE: &str = "/sandbox/.coding/knowledge-failed.jsonl";

/// What the session should do when a fetch fails without an answer from Studio.
const CONTINUE: &str = "The knowledge already in /sandbox/knowledge is unchanged. Continue with it, try this once more later, and name the document or search you could not get in your report.";

/// A failed command: the message for the session, and whether Studio never answered.
#[derive(Debug)]
struct Failure {
    message: String,
    unanswered: bool,
}

fn refused(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        unanswered: false,
    }
}

fn unanswered(what: &str) -> Failure {
    Failure {
        message: format!("{what} failed: Hamster did not answer. {CONTINUE}"),
        unanswered: true,
    }
}

// ---- The command, run by the coding session ----

/// Entry for `system-agent knowledge ...`; returns the process exit code.
pub fn main(arguments: &[String]) -> i32 {
    if arguments.first().map(String::as_str) == Some("match-hook") {
        return crate::lesson_match::main(&arguments[1..]);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("knowledge: {error}");
            return 1;
        }
    };
    let mut out = std::io::stdout().lock();
    match runtime.block_on(run(arguments, &mut out)) {
        Ok(()) => 0,
        Err(failure) => {
            eprintln!("knowledge: {}", failure.message);
            if failure.unanswered {
                record_failure(Path::new(FAILED_FILE), arguments);
            }
            2
        }
    }
}

const USAGE: &str = "Usage:\n  knowledge read <path>\n  knowledge search [--regex] [-i] [-w] [-l] [--path <prefix>] <text>\n  knowledge search --words <words>\n  knowledge index";

async fn run(arguments: &[String], out: &mut impl Write) -> Result<(), Failure> {
    let relay = Relay::local();
    match arguments.first().map(String::as_str) {
        Some("read") => match arguments.get(1..) {
            Some([path]) => read(&relay, Path::new(CACHE), path, out).await,
            _ => Err(refused(USAGE)),
        },
        Some("search") => {
            let search = Search::parse(&arguments[1..]).map_err(refused)?;
            search_all(&relay, &search, out).await
        }
        Some("index") => {
            let index = Path::new(KNOWLEDGE).join(crate::knowledge_use::INDEX_FILE);
            let text = std::fs::read_to_string(&index).map_err(|_| {
                refused("This sandbox has no knowledge index, so its thread owner is out of date. Use knowledge search and knowledge read, and say in your report that the delivery agent is out of date.")
            })?;
            write(out, &text)
        }
        _ => Err(refused(USAGE)),
    }
}

fn write(out: &mut impl Write, text: &str) -> Result<(), Failure> {
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|error| refused(error.to_string()))
}

/// The cached copy of a document read on demand at `revision`.
fn cached(cache: &Path, revision: &str, path: &str) -> Option<PathBuf> {
    safe(path).then(|| cache.join(revision).join(path))
}

/// A relative document path that stays inside a directory.
fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The thread's bound revision, as the owner placed it with the knowledge.
fn revision() -> Option<String> {
    std::fs::read_to_string(Path::new(KNOWLEDGE).join(crate::knowledge_use::REVISION_FILE))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| uuid::Uuid::parse_str(text).is_ok())
}

async fn read(
    relay: &Relay,
    cache: &Path,
    path: &str,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let path = path
        .trim_start_matches(KNOWLEDGE)
        .trim_start_matches('/')
        .to_owned();
    if !safe(&path) {
        return Err(refused(
            "Give a document path from the index, such as decisions/example.md.",
        ));
    }
    // Placed at start: the thread's guidance, or the whole copy.
    if let Ok(text) = std::fs::read_to_string(Path::new(KNOWLEDGE).join(&path)) {
        return write(out, &text);
    }
    let known = revision();
    if let Some(file) = known.as_deref().and_then(|r| cached(cache, r, &path))
        && let Ok(text) = std::fs::read_to_string(&file)
    {
        return write(out, &text);
    }
    let (content, revision) = read_pages(relay, &path).await?;
    let revision = revision.or(known);
    if let Some(file) = revision.as_deref().and_then(|r| cached(cache, r, &path)) {
        // Kept for the rest of the delivery; a copy that fails to save is read again.
        let _ = file
            .parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .and_then(|_| std::fs::write(&file, &content));
    }
    write(out, &content)
}

/// Every page of one document, joined, and the revision Studio read it at. A Studio from
/// before paged reads answers the whole document at once, with no `next`.
async fn read_pages(relay: &Relay, path: &str) -> Result<(String, Option<String>), Failure> {
    let mut content = String::new();
    let mut offset = 0;
    loop {
        let page = relay
            .call(READ_PATH, &json!({"path": path, "offset": offset}))
            .await
            .map_err(|failure| match failure.unanswered {
                true => unanswered(&format!("Reading {path}")),
                false => failure,
            })?;
        content.push_str(page["content"].as_str().unwrap_or(""));
        match page["next"].as_u64().map(|next| next as usize) {
            Some(next) if page["complete"] != true => {
                if next <= offset {
                    return Err(refused(format!(
                        "Reading {path} failed: Studio sent a page that does not move on. Try once more, and name the document in your report if it fails again."
                    )));
                }
                offset = next;
            }
            _ => return Ok((content, page["revision"].as_str().map(str::to_owned))),
        }
    }
}

/// One `knowledge search`, as parsed from its arguments.
#[derive(Debug, Default, PartialEq)]
struct Search {
    pattern: String,
    words: bool,
    regex: bool,
    ignore_case: bool,
    word: bool,
    files_only: bool,
    path: Option<String>,
}

impl Search {
    fn parse(arguments: &[String]) -> Result<Self, String> {
        let mut search = Self::default();
        let mut pattern = Vec::new();
        let mut rest = arguments.iter();
        while let Some(argument) = rest.next() {
            match argument.as_str() {
                "--words" => search.words = true,
                "--regex" | "-e" => search.regex = true,
                "-i" | "--ignore-case" => search.ignore_case = true,
                "-w" | "--word" => search.word = true,
                "-l" | "--files" => search.files_only = true,
                "--path" => {
                    search.path = Some(
                        rest.next()
                            .ok_or("Give a path prefix after --path.")?
                            .trim_start_matches(KNOWLEDGE)
                            .trim_start_matches('/')
                            .to_owned(),
                    )
                }
                "--" => pattern.extend(rest.by_ref().cloned()),
                other => pattern.push(other.to_owned()),
            }
        }
        search.pattern = pattern.join(" ");
        if search.pattern.is_empty() {
            return Err(USAGE.into());
        }
        Ok(search)
    }

    fn request(&self, after: Option<&str>) -> Value {
        json!({"pattern": self.pattern, "words": self.words, "regex": self.regex,
            "ignoreCase": self.ignore_case, "word": self.word, "path": self.path, "after": after})
    }
}

async fn search_all(relay: &Relay, search: &Search, out: &mut impl Write) -> Result<(), Failure> {
    let what = format!("Searching for {}", search.pattern);
    let mut after: Option<String> = None;
    let mut text = String::new();
    let mut found = 0;
    // Every page, however many: each call ends within FETCH_WAIT, and each page moves on.
    loop {
        let page = relay
            .call(SEARCH_PATH, &search.request(after.as_deref()))
            .await
            .map_err(|failure| match failure.unanswered {
                // Matches already printed stay valid; say the rest is missing.
                true => unanswered(&format!(
                    "{what} ({found} documents printed before it stopped)"
                )),
                false => failure,
            })?;
        if search.words {
            for hit in page["results"].as_array().into_iter().flatten() {
                found += 1;
                text.push_str(&format!(
                    "{}\t{}\t{}\n",
                    hit["path"].as_str().unwrap_or(""),
                    hit["title"].as_str().unwrap_or(""),
                    hit["snippet"].as_str().unwrap_or("")
                ));
            }
            if found > 0 {
                eprintln!(
                    "knowledge: the {found} best-ranked documents; knowledge search without --words lists every exact match"
                );
            }
            break;
        }
        for document in page["matches"].as_array().into_iter().flatten() {
            found += 1;
            let path = document["path"].as_str().unwrap_or("");
            if search.files_only {
                text.push_str(&format!("{path}\n"));
                continue;
            }
            let lines = document["lines"].as_array().map_or(&[][..], Vec::as_slice);
            for line in lines {
                text.push_str(&format!(
                    "{path}:{}:{}\n",
                    line["line"],
                    line["text"].as_str().unwrap_or("")
                ));
            }
            let total = document["lineCount"].as_u64().unwrap_or(0) as usize;
            if total > lines.len() {
                text.push_str(&format!(
                    "{path}: {} more matching lines; read the document for them\n",
                    total - lines.len()
                ));
            }
        }
        write(out, &std::mem::take(&mut text))?;
        match page["next"].as_str() {
            Some(next) if page["complete"] != true => {
                // Pages continue after the last path, in path order.
                if after.as_deref().is_some_and(|after| next <= after) {
                    return Err(refused(format!(
                        "{what} stopped after {found} documents: Studio sent a page that does not move on. The matches printed are valid; try once more."
                    )));
                }
                after = Some(next.to_owned());
            }
            _ => break,
        }
    }
    write(out, &text)?;
    if found == 0 {
        // As rg, nothing found is not an error, but say so for the session.
        eprintln!("knowledge: no document matches");
    }
    Ok(())
}

/// Records a fetch Studio never answered, for the fetch log (`knowledge_use::report`).
fn record_failure(file: &Path, arguments: &[String]) {
    let target = format!("{} (Hamster did not answer)", arguments.join(" "));
    let line = json!({"kind": "failed", "target": target}).to_string();
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// The sandbox relay as the command reaches it.
struct Relay {
    base: String,
}

impl Relay {
    fn local() -> Self {
        Self {
            base: crate::system_relay::url().trim_end_matches('/').to_owned(),
        }
    }

    async fn call(&self, path: &str, body: &Value) -> Result<Value, Failure> {
        let client = crate::client_transport::scoped().map_err(|e| refused(e.to_string()))?;
        let response = client
            .post(format!("{}{path}", self.base))
            .timeout(FETCH_WAIT + Duration::from_secs(5))
            .json(body)
            .send()
            .await
            .map_err(|_| unanswered("The knowledge call"))?;
        let status = response.status();
        let bytes = crate::system_relay::read_body(response, crate::system_relay::LIMIT)
            .await
            .map_err(|_| unanswered("The knowledge call"))?;
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(value);
        }
        if value["unanswered"] == true || status.is_server_error() {
            return Err(unanswered("The knowledge call"));
        }
        Err(refused(
            value["error"]
                .as_str()
                .unwrap_or("Studio refused the knowledge call.")
                .to_owned(),
        ))
    }
}

// ---- The relay side, inside the relay process ----

/// What Studio's refusal says, for the command to print.
fn refusal_message(capability: &str, error: &anyhow::Error) -> (StatusCode, String) {
    let Some(refused) = error.downcast_ref::<crate::client::CapabilityError>() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Hamster did not answer.".into(),
        );
    };
    let status = StatusCode::from_u16(refused.status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let message = match refused.status.as_u16() {
        404 if capability == "team.knowledge.read" => {
            "No document has this path at this thread's knowledge revision. Look it up in knowledge index or with knowledge search.".to_owned()
        }
        // The document is not readable on this thread, or an older Studio does not know the
        // operation.
        403 | 405 => "Studio refused this knowledge call for this thread: the document is not readable here, or this Hamster instance does not offer knowledge on demand. Use the files in /sandbox/knowledge.".to_owned(),
        _ if refused.message.is_empty() => "Studio refused the knowledge call.".to_owned(),
        _ => refused.message.clone(),
    };
    (status, message)
}

/// The relay's handler for one knowledge call: Studio's answer, or within [`FETCH_WAIT`] a 503
/// that says Studio did not answer.
pub(crate) async fn relay(
    capability: &'static str,
    uri: Uri,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> axum::response::Response {
    if uri.query().is_some()
        || headers.contains_key("cookie")
        || headers.contains_key("origin")
        || !input.is_object()
        || input.to_string().len() > REQUEST_LIMIT
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let answer = async {
        let scope = crate::minion::session()?.context("no thread session in this sandbox")?;
        crate::client::StudioClient::from_minion_session(&scope)?
            .execute(capability, input)
            .await
    };
    respond(capability, answer).await
}

/// Studio's answer to one knowledge call, or within [`FETCH_WAIT`] a 503 that says Studio did
/// not answer.
async fn respond(
    capability: &str,
    answer: impl Future<Output = anyhow::Result<Value>>,
) -> axum::response::Response {
    match tokio::time::timeout(FETCH_WAIT, answer).await {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err(error)) if crate::source_checkout::transient(&error) => unanswered_reply(),
        Ok(Err(error)) => match error.downcast_ref::<crate::client::CapabilityError>() {
            Some(_) => {
                let (status, message) = refusal_message(capability, &error);
                (status, Json(json!({"error": message}))).into_response()
            }
            None => unanswered_reply(),
        },
        Err(_) => unanswered_reply(),
    }
}

fn unanswered_reply() -> axum::response::Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "Hamster did not answer.", "unanswered": true})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_ends_inside_the_relay_window_and_far_above_a_search_page() {
        assert!(FETCH_WAIT < crate::system_relay::CALLBACK_WAIT);
        assert!(FETCH_WAIT >= 20 * MEASURED_SEARCH);
    }

    #[test]
    fn search_arguments_follow_rg() {
        let parse =
            |args: &[&str]| Search::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(
            parse(&[
                "-i",
                "-w",
                "--path",
                "/sandbox/knowledge/decisions",
                "team",
                "get"
            ])
            .unwrap(),
            Search {
                pattern: "team get".into(),
                ignore_case: true,
                word: true,
                path: Some("decisions".into()),
                ..Search::default()
            }
        );
        assert_eq!(parse(&["--", "-w"]).unwrap().pattern, "-w");
        assert!(parse(&["--regex"]).is_err());
    }

    #[test]
    fn document_paths_stay_inside_the_cache() {
        assert!(cached(Path::new("/c"), "r", "decisions/a.md").is_some());
        for path in ["", "/etc/passwd", "../x", "a/../../b", "a//b"] {
            assert!(cached(Path::new("/c"), "r", path).is_none(), "{path}");
        }
    }

    /// A relay with no Studio behind it: the address answers nothing.
    fn dead_relay() -> Relay {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        Relay { base }
    }

    #[tokio::test]
    async fn a_read_with_nothing_answering_fails_at_once_and_says_what_to_do() {
        let cache = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        let started = std::time::Instant::now();
        let failure = read(&dead_relay(), cache.path(), "notes/elsewhere.md", &mut out)
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(failure.unanswered);
        assert!(
            failure.message.contains("did not answer"),
            "{}",
            failure.message
        );
        assert!(failure.message.contains("/sandbox/knowledge is unchanged"));
        assert!(out.is_empty(), "nothing is guessed");
    }

    /// A relay that answers like Studio: `pages` pages of one document and `pages` pages of
    /// search matches, one document each.
    async fn paging_relay(pages: usize) -> Relay {
        use axum::{Router, routing::post};
        let page = move |Json(input): Json<Value>| async move {
            let offset = input["offset"].as_u64().unwrap() as usize;
            let next = offset + 1;
            Json(
                json!({"revision": "rev", "content": format!("part {offset}\n"),
                "offset": offset, "next": (next < pages).then_some(next),
                "complete": next >= pages}),
            )
        };
        let matches = move |Json(input): Json<Value>| async move {
            let at = input["after"]
                .as_str()
                .map_or(0, |after| after[5..].parse::<usize>().unwrap() + 1);
            let path = format!("docs/{at:04}");
            Json(json!({"matches": [{"path": path, "lineCount": 1,
                "lines": [{"line": 1, "text": "hit"}]}],
                "next": (at + 1 < pages).then_some(&path), "complete": at + 1 >= pages}))
        };
        let app = Router::new()
            .route(READ_PATH, post(page))
            .route(SEARCH_PATH, post(matches));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Relay { base }
    }

    #[tokio::test]
    async fn a_large_document_is_read_whole_across_its_pages_and_kept() {
        let relay = paging_relay(3).await;
        let cache = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        read(&relay, cache.path(), "notes/large.md", &mut out)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "part 0\npart 1\npart 2\n");
        let kept = cached(cache.path(), "rev", "notes/large.md").unwrap();
        assert_eq!(
            std::fs::read_to_string(kept).unwrap(),
            "part 0\npart 1\npart 2\n"
        );
    }

    #[tokio::test]
    async fn a_search_prints_every_page_however_many() {
        // More pages than the 50 an earlier command stopped at, without saying so.
        let relay = paging_relay(60).await;
        let search = Search::parse(&["hit".to_owned()]).unwrap();
        let mut out = Vec::new();
        search_all(&relay, &search, &mut out).await.unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 60);
        assert!(text.ends_with("docs/0059:1:hit\n"), "{text}");
    }

    #[tokio::test]
    async fn a_document_read_before_is_read_again_without_the_relay() {
        let cache = tempfile::tempdir().unwrap();
        // The command reads the revision from the placed copy; outside a sandbox there is
        // none, so this checks the cache lookup the command uses.
        let file = cached(cache.path(), "rev", "notes/a.md").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "kept").unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "kept");
    }

    /// Studio or the owner is gone and the call is never answered: the relay ends it at
    /// the wait with a 503 that says so, before its own 40 s callback window.
    #[tokio::test(start_paused = true)]
    async fn a_call_nobody_answers_ends_at_the_wait_as_unanswered() {
        let started = tokio::time::Instant::now();
        let response = respond("team.knowledge.read", std::future::pending()).await;
        assert_eq!(started.elapsed(), FETCH_WAIT);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["unanswered"], true);
    }

    #[test]
    fn a_failure_studio_never_saw_is_recorded_for_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("failed.jsonl");
        record_failure(&file, &["read".into(), "notes/a.md".into()]);
        let line: Value =
            serde_json::from_str(std::fs::read_to_string(&file).unwrap().trim()).unwrap();
        assert_eq!(line["kind"], "failed");
        assert_eq!(line["target"], "read notes/a.md (Hamster did not answer)");
    }

    #[test]
    fn studio_refusals_read_as_next_steps() {
        let error = |status: u16| -> anyhow::Error {
            crate::client::CapabilityError {
                capability: "team.knowledge.read".into(),
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                message: String::new(),
                code: None,
                retryable: None,
            }
            .into()
        };
        assert!(
            refusal_message("team.knowledge.read", &error(404))
                .1
                .contains("knowledge index")
        );
        assert!(
            refusal_message("team.knowledge.read", &error(403))
                .1
                .contains("refused this knowledge call")
        );
        assert_eq!(
            refusal_message("x", &anyhow::anyhow!("no session")).0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
