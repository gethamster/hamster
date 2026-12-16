//! A deterministic inventory of one repository at one commit: the code anchors a
//! vocabulary term can point at (types, tables, routes, packages, settings, docs) and
//! the identifier words the product actually uses.
//!
//! The inventory is the vocabulary verifier's veto: a learned anchor must resolve
//! here and a learned name must appear here or in cited evidence. It is therefore
//! computed by Studio from source it fetched itself, never accepted from an agent.
//! Scanners are small and lexical on purpose; a scanner that cannot finish reports
//! itself in `incomplete` rather than returning a silently partial answer.
mod scanners;

use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

pub use scanners::default_scanners;

pub const SCHEMA_VERSION: u32 = 1;
/// Files larger than this are not read.
pub const MAX_FILE_BYTES: usize = 512 * 1024;
/// A tree with more files than this is scanned up to the bound and marked incomplete.
pub const MAX_FILES: usize = 20_000;
/// Identifier phrases kept, most frequent first.
pub const MAX_IDENTIFIERS: usize = 5_000;
/// Anchors kept; beyond this the inventory is incomplete.
pub const MAX_ANCHORS: usize = 50_000;

/// One place in the product a term can stand for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Anchor {
    /// A source file, or a named item declared in it.
    Code {
        path: String,
        symbol: Option<String>,
    },
    /// A package or crate.
    Pkg { name: String },
    /// An HTTP route.
    Route { method: String, path: String },
    /// A database table, or one of its columns.
    Table {
        table: String,
        column: Option<String>,
    },
    /// A feature flag.
    Flag { name: String },
    /// An environment variable the product reads.
    Env { name: String },
    /// A command-line command.
    Cli { name: String },
    /// A user-interface surface.
    Ui { name: String },
    /// A document, or one of its headings.
    Doc {
        path: String,
        heading: Option<String>,
    },
}

impl fmt::Display for Anchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code {
                path,
                symbol: Some(s),
            } => write!(f, "code:{path}#{s}"),
            Self::Code { path, symbol: None } => write!(f, "code:{path}"),
            Self::Pkg { name } => write!(f, "pkg:{name}"),
            Self::Route { method, path } => write!(f, "route:{method} {path}"),
            Self::Table {
                table,
                column: Some(c),
            } => write!(f, "table:{table}.{c}"),
            Self::Table {
                table,
                column: None,
            } => write!(f, "table:{table}"),
            Self::Flag { name } => write!(f, "flag:{name}"),
            Self::Env { name } => write!(f, "env:{name}"),
            Self::Cli { name } => write!(f, "cli:{name}"),
            Self::Ui { name } => write!(f, "ui:{name}"),
            Self::Doc {
                path,
                heading: Some(h),
            } => write!(f, "doc:{path}#{h}"),
            Self::Doc {
                path,
                heading: None,
            } => write!(f, "doc:{path}"),
        }
    }
}

/// Why an anchor string could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidAnchor(pub String);

impl fmt::Display for InvalidAnchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid anchor {:?}: write kind:locator, for example table:release_cohorts or route:POST /api/cohorts",
            self.0
        )
    }
}

impl std::error::Error for InvalidAnchor {}

const METHODS: &[&str] = &[
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "ANY",
];

impl FromStr for Anchor {
    type Err = InvalidAnchor;

    fn from_str(written: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidAnchor(written.to_owned());
        let text = written.trim();
        let (kind, locator) = text.split_once(':').ok_or_else(invalid)?;
        let locator = locator.trim();
        if locator.is_empty() || locator.len() > 512 || locator.contains('\n') {
            return Err(invalid());
        }
        let split = |s: &str, at: char| match s.split_once(at) {
            Some((a, b)) if !a.is_empty() && !b.is_empty() => (a.to_owned(), Some(b.to_owned())),
            _ => (s.to_owned(), None),
        };
        Ok(match kind.trim() {
            "code" => {
                let (path, symbol) = split(locator, '#');
                Self::Code { path, symbol }
            }
            "pkg" => Self::Pkg {
                name: locator.to_owned(),
            },
            "route" => {
                let (method, path) = locator.split_once(' ').ok_or_else(invalid)?;
                let method = method.to_ascii_uppercase();
                let path = path.trim();
                if !METHODS.contains(&method.as_str()) || !path.starts_with('/') {
                    return Err(invalid());
                }
                Self::Route {
                    method,
                    path: path.to_owned(),
                }
            }
            "table" => {
                let (table, column) = split(locator, '.');
                Self::Table { table, column }
            }
            "flag" => Self::Flag {
                name: locator.to_owned(),
            },
            "env" => Self::Env {
                name: locator.to_owned(),
            },
            "cli" => Self::Cli {
                name: locator.to_owned(),
            },
            "ui" => Self::Ui {
                name: locator.to_owned(),
            },
            "doc" => {
                let (path, heading) = split(locator, '#');
                Self::Doc { path, heading }
            }
            _ => return Err(invalid()),
        })
    }
}

/// Read access to one repository snapshot.
pub trait Tree {
    /// Repository-relative file paths, `/`-separated.
    fn files(&self) -> Vec<String>;
    /// Bytes of one file, if present.
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

/// An in-memory tree, for archives and tests.
#[derive(Default)]
pub struct MemoryTree {
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Tree for MemoryTree {
    fn files(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.files.get(path).cloned()
    }
}

/// What scanners add to while one inventory is built.
#[derive(Default)]
pub struct InventoryBuilder {
    anchors: BTreeSet<Anchor>,
    identifiers: BTreeMap<String, u32>,
    incomplete: BTreeSet<String>,
}

impl InventoryBuilder {
    pub fn anchor(&mut self, anchor: Anchor) {
        if self.anchors.len() >= MAX_ANCHORS {
            self.incomplete.insert("anchors".into());
            return;
        }
        if let Some(name) = anchor_name(&anchor) {
            self.identifier(&name);
        }
        self.anchors.insert(anchor);
    }
    /// Counts the words an identifier is made of, as one phrase.
    pub fn identifier(&mut self, name: &str) {
        if let Some(phrase) = identifier_phrase(name) {
            *self.identifiers.entry(phrase).or_default() += 1;
        }
    }
    pub fn incomplete(&mut self, scanner: &str) {
        self.incomplete.insert(scanner.to_owned());
    }
}

/// The name an anchor declares, if it declares one.
fn anchor_name(anchor: &Anchor) -> Option<String> {
    match anchor {
        Anchor::Code {
            symbol: Some(s), ..
        } => Some(s.clone()),
        Anchor::Table {
            table,
            column: None,
        } => Some(table.clone()),
        Anchor::Pkg { name }
        | Anchor::Cli { name }
        | Anchor::Ui { name }
        | Anchor::Flag { name } => Some(name.clone()),
        Anchor::Route { path, .. } => path
            .split('/')
            .rev()
            .find(|s| !s.is_empty() && !s.starts_with([':', '{', '[']))
            .map(str::to_owned),
        Anchor::Doc {
            heading: Some(h), ..
        } => Some(h.clone()),
        _ => None,
    }
}

/// Splits `ReleaseCohort`, `release_cohorts` or `release-cohort` into lowercase words
/// joined by one space. Single characters and digits-only parts are dropped.
pub fn identifier_phrase(name: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        let boundary = c.is_uppercase()
            && !current.is_empty()
            && (chars[i - 1].is_lowercase()
                || chars.get(i + 1).is_some_and(|n| n.is_lowercase())
                    && chars[i - 1].is_uppercase());
        if boundary {
            words.push(std::mem::take(&mut current));
        }
        current.extend(c.to_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    let words: Vec<String> = words
        .into_iter()
        .filter(|w| w.chars().count() > 1 && !w.chars().all(|c| c.is_ascii_digit()))
        .collect();
    (!words.is_empty() && words.len() <= 6).then(|| words.join(" "))
}

/// One repository at one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub schema_version: u32,
    pub repo: String,
    pub commit: String,
    pub anchors: BTreeSet<Anchor>,
    /// Identifier phrases and how often the product declares them.
    pub identifiers: BTreeMap<String, u32>,
    /// Repository-relative paths that were scanned.
    pub paths: BTreeSet<String>,
    /// Scanners or bounds that could not finish.
    pub incomplete: Vec<String>,
}

/// How an anchor fares against one inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Resolved,
    Dangling,
}

impl Inventory {
    /// Whether the anchor exists at this commit. A file anchor resolves when the file
    /// was scanned; a table anchor when the table (and column, if named) exists.
    pub fn resolve(&self, anchor: &Anchor) -> Resolution {
        let found = self.anchors.contains(anchor)
            || match anchor {
                Anchor::Code { path, symbol: None }
                | Anchor::Doc {
                    path,
                    heading: None,
                } => self.paths.contains(path),
                Anchor::Route { method, path } if method == "ANY" => self
                    .anchors
                    .iter()
                    .any(|a| matches!(a, Anchor::Route { path: p, .. } if p == path)),
                _ => false,
            };
        if found {
            Resolution::Resolved
        } else {
            Resolution::Dangling
        }
    }

    /// Whether a phrase is one the product's own identifiers use.
    pub fn names(&self, phrase: &str) -> bool {
        identifier_phrase(phrase).is_some_and(|p| {
            self.identifiers.contains_key(&p)
                || self.identifiers.contains_key(&format!("{p}s"))
                || p.strip_suffix('s')
                    .is_some_and(|s| self.identifiers.contains_key(s))
        })
    }

    /// Anchors whose declared name shares a word with the phrase, best first.
    pub fn candidates(&self, phrase: &str, limit: usize) -> Vec<&Anchor> {
        let Some(wanted) = identifier_phrase(phrase) else {
            return Vec::new();
        };
        let wanted: BTreeSet<&str> = wanted.split(' ').collect();
        let stem = |w: &str| w.trim_end_matches('s').to_owned();
        let wanted: BTreeSet<String> = wanted.iter().map(|w| stem(w)).collect();
        let mut scored: Vec<(usize, &Anchor)> = self
            .anchors
            .iter()
            .filter_map(|a| {
                let name = identifier_phrase(&anchor_name(a)?)?;
                let shared = name
                    .split(' ')
                    .filter(|w| wanted.contains(&stem(w)))
                    .count();
                (shared > 0).then_some((shared, a))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored.into_iter().take(limit).map(|(_, a)| a).collect()
    }

    /// Builds a reusable inverted index for repeated candidate lookups against this
    /// inventory without rescanning every anchor per phrase.
    pub fn candidate_index(&self) -> CandidateIndex {
        CandidateIndex::build(self)
    }
}

/// Inverted stem index over an [`Inventory`]'s anchors for fast repeated candidate lookups.
/// Produces the exact same results and tie-breaking order as [`Inventory::candidates`].
#[derive(Clone, Debug)]
pub struct CandidateIndex {
    anchors: Vec<Anchor>,
    postings: HashMap<String, Vec<usize>>,
}

impl CandidateIndex {
    pub fn build(inventory: &Inventory) -> Self {
        let anchors: Vec<Anchor> = inventory.anchors.iter().cloned().collect();
        let mut postings: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, anchor) in anchors.iter().enumerate() {
            let Some(raw) = anchor_name(anchor) else {
                continue;
            };
            let Some(name) = identifier_phrase(&raw) else {
                continue;
            };
            for word in name.split(' ') {
                let stem = word.trim_end_matches('s').to_owned();
                postings.entry(stem).or_default().push(idx);
            }
        }
        Self { anchors, postings }
    }

    /// Anchors whose declared name shares a word with `phrase`, best first.
    pub fn candidates(&self, phrase: &str, limit: usize) -> Vec<&Anchor> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(wanted) = identifier_phrase(phrase) else {
            return Vec::new();
        };
        let wanted: BTreeSet<String> = wanted
            .split(' ')
            .map(|w| w.trim_end_matches('s').to_owned())
            .collect();
        let mut counts: HashMap<usize, usize> = HashMap::new();
        for stem in &wanted {
            if let Some(list) = self.postings.get(stem) {
                for &idx in list {
                    *counts.entry(idx).or_default() += 1;
                }
            }
        }
        let mut scored: Vec<(usize, usize)> = counts
            .into_iter()
            .map(|(idx, shared)| (shared, idx))
            .collect();
        // `self.anchors` is already in `BTreeSet<Anchor>` order, so `idx` matches `Anchor::cmp`.
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, idx)| &self.anchors[idx])
            .collect()
    }
}

/// A scanner reads the tree and records what it finds.
pub trait Scanner: Send + Sync {
    fn name(&self) -> &'static str;
    fn scan(&self, tree: &dyn Tree, files: &[String], out: &mut InventoryBuilder);
}

const SKIPPED_DIRECTORIES: &[&str] = &[
    "node_modules",
    "target",
    ".git",
    "dist",
    "build",
    "vendor",
    ".next",
    "coverage",
    "__pycache__",
];

/// Scans one repository snapshot.
pub fn scan(repo: &str, commit: &str, tree: &dyn Tree, scanners: &[Box<dyn Scanner>]) -> Inventory {
    scan_inner(repo, commit, tree, scanners, None)
}

/// Scans one repository snapshot with brief cooperative sleeps every `pause_every` file reads
/// and between scanners, so background scans do not exhaust CFS CPU quota on small pods.
pub fn scan_paced(
    repo: &str,
    commit: &str,
    tree: &dyn Tree,
    scanners: &[Box<dyn Scanner>],
    pause_every: usize,
    pause: Duration,
) -> Inventory {
    let paced = PacedTree {
        inner: tree,
        pause_every: pause_every.max(1),
        pause,
        reads: Cell::new(0),
    };
    scan_inner(repo, commit, &paced, scanners, Some(pause))
}

struct PacedTree<'a> {
    inner: &'a dyn Tree,
    pause_every: usize,
    pause: Duration,
    reads: Cell<usize>,
}

impl Tree for PacedTree<'_> {
    fn files(&self) -> Vec<String> {
        self.inner.files()
    }
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let count = self.reads.get().wrapping_add(1);
        self.reads.set(count);
        if count.is_multiple_of(self.pause_every) && !self.pause.is_zero() {
            std::thread::sleep(self.pause);
        }
        self.inner.read(path)
    }
}

fn scan_inner(
    repo: &str,
    commit: &str,
    tree: &dyn Tree,
    scanners: &[Box<dyn Scanner>],
    between_scanners: Option<Duration>,
) -> Inventory {
    let mut builder = InventoryBuilder::default();
    let mut files: Vec<String> = tree
        .files()
        .into_iter()
        .filter(|path| {
            !path
                .split('/')
                .any(|part| SKIPPED_DIRECTORIES.contains(&part) || part.is_empty() || part == "..")
        })
        .collect();
    files.sort();
    if files.len() > MAX_FILES {
        files.truncate(MAX_FILES);
        builder.incomplete("files");
    }
    for scanner in scanners {
        scanner.scan(tree, &files, &mut builder);
        if let Some(pause) = between_scanners
            && !pause.is_zero()
        {
            std::thread::sleep(pause);
        }
    }
    let mut identifiers: Vec<(String, u32)> = builder.identifiers.into_iter().collect();
    if identifiers.len() > MAX_IDENTIFIERS {
        identifiers.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        identifiers.truncate(MAX_IDENTIFIERS);
        builder.incomplete.insert("identifiers".into());
    }
    Inventory {
        schema_version: SCHEMA_VERSION,
        repo: repo.to_owned(),
        commit: commit.to_owned(),
        anchors: builder.anchors,
        identifiers: identifiers.into_iter().collect(),
        paths: files.into_iter().collect(),
        incomplete: builder.incomplete.into_iter().collect(),
    }
}

/// Text of a file within the size bound, if it is UTF-8.
pub(crate) fn text(tree: &dyn Tree, path: &str) -> Option<String> {
    let bytes = tree.read(path)?;
    (bytes.len() <= MAX_FILE_BYTES).then(|| String::from_utf8(bytes).ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_round_trip_through_their_written_form() {
        for written in [
            "code:src/brief.ts#Brief",
            "code:src/brief.ts",
            "pkg:hamster-web",
            "route:POST /api/briefs/:id",
            "table:briefs",
            "table:briefs.status",
            "env:DATABASE_URL",
            "cli:migrate",
            "doc:docs/briefs.md#Writing a brief",
        ] {
            let anchor: Anchor = written.parse().expect(written);
            assert_eq!(anchor.to_string(), written);
        }
        assert_eq!(
            "route:post /x".parse::<Anchor>().unwrap().to_string(),
            "route:POST /x"
        );
        for bad in [
            "briefs",
            "table:",
            "route:FETCH /x",
            "route:GET x",
            "nope:x",
        ] {
            assert!(bad.parse::<Anchor>().is_err(), "{bad}");
        }
    }

    #[test]
    fn identifiers_split_into_words() {
        assert_eq!(
            identifier_phrase("ReleaseCohort").as_deref(),
            Some("release cohort")
        );
        assert_eq!(
            identifier_phrase("release_cohorts").as_deref(),
            Some("release cohorts")
        );
        assert_eq!(
            identifier_phrase("HTTPServer").as_deref(),
            Some("http server")
        );
        assert_eq!(identifier_phrase("x_2024").as_deref(), None);
    }

    #[test]
    fn candidate_index_matches_linear_candidates_including_repeated_stems() {
        let mut tree = MemoryTree::default();
        tree.files.insert(
            "src/brief.rs".into(),
            b"pub struct Brief {}\npub struct BriefBriefs {}\npub struct ReleaseBrief {}\npub fn other() {}\n"
                .to_vec(),
        );
        tree.files.insert(
            "migrations/001.sql".into(),
            b"CREATE TABLE briefs (id uuid); CREATE TABLE release_cohorts (id uuid);".to_vec(),
        );
        let inv = scan("acme/app", "abc", &tree, &default_scanners());
        let paced = scan_paced(
            "acme/app",
            "abc",
            &tree,
            &default_scanners(),
            1,
            Duration::ZERO,
        );
        assert_eq!(inv, paced);

        let index = inv.candidate_index();
        for phrase in [
            "brief",
            "briefs",
            "release brief",
            "cohort",
            "unmatched",
            "",
        ] {
            for limit in [0, 1, 2, 6, 50] {
                assert_eq!(
                    index.candidates(phrase, limit),
                    inv.candidates(phrase, limit),
                    "mismatch for phrase={phrase:?} limit={limit}"
                );
            }
        }
        // Repeated stem in `BriefBriefs` scores 2 against "brief", beating single-match anchors.
        let top = index.candidates("brief", 1);
        assert_eq!(top[0].to_string(), "code:src/brief.rs#BriefBriefs");
    }
}
