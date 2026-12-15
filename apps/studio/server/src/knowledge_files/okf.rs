//! OKF concept codec and the versioned Supabuild extension (ADR 0007).
//! Frontmatter is the only source of lifecycle state and typed relationships;
//! everything here is derived from exact published bytes and never stored apart.
use serde_yaml::{Mapping, Value as Yaml};
use uuid::Uuid;

pub const EXTENSION: &str = "supabuild";

/// Lifecycle a concept claims. Agents may only author `Proposed`; the others are
/// written by System's human acceptance command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Proposed,
    Accepted,
    Rejected,
    Superseded,
    /// An accepted record an authorized person withdrew without a replacement.
    Retired,
}

impl Status {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "proposed" => Some(Self::Proposed),
            "accepted" => Some(Self::Accepted),
            "rejected" => Some(Self::Rejected),
            "superseded" => Some(Self::Superseded),
            "retired" => Some(Self::Retired),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Superseded => "superseded",
            Self::Retired => "retired",
        }
    }
}

/// How a reader should treat a concept: guidance, a proposal, history, or reference.
pub fn standing(status: Option<Status>) -> &'static str {
    match status {
        Some(Status::Accepted) => "accepted",
        Some(Status::Proposed) => "proposed",
        Some(Status::Rejected | Status::Superseded | Status::Retired) => "historical",
        None => "reference",
    }
}

/// How many of the target one source holds, written on `has` links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cardinality {
    One,
    Many,
}

impl Cardinality {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "one" => Some(Self::One),
            "many" => Some(Self::Many),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::One => "one",
            Self::Many => "many",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub rel: String,
    /// Stable document ID or bundle-relative path, as written.
    pub target: String,
    /// Only meaningful on `has`; older readers ignore it.
    pub cardinality: Option<Cardinality>,
}

/// Who made a term's current wording. Precedence: a person's change beats a learned
/// one, and a learned one beats the built-in seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    Seed,
    Learned,
    Human,
}

impl Origin {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "seed" => Some(Self::Seed),
            "learned" => Some(Self::Learned),
            "human" => Some(Self::Human),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seed => "seed",
            Self::Learned => "learned",
            Self::Human => "human",
        }
    }
}

/// A name agents must not use for a term, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Avoid {
    pub name: String,
    pub reason: String,
}

/// `supabuild.term` on a `type: term` document: the project's own name for one concept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermSpec {
    pub origin: Origin,
    pub preferred: String,
    pub aliases: Vec<String>,
    pub avoid: Vec<Avoid>,
    /// Business identity and population, in one or two sentences.
    pub definition: String,
    pub identity: Option<String>,
    pub states: Vec<String>,
    /// Inventory anchors as written; resolved per commit, never trusted as resolved.
    pub represents: Vec<String>,
    /// How this concept relates to other terms. Never binding: guidance selection, closure
    /// and delivery binding do not follow them (they are not OKF links).
    pub relations: Vec<Relation>,
    /// How agents should write about the concept, written by a person only. Never a rule.
    pub instruction: Option<String>,
}

/// One relation from a term to another term.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Relation {
    pub rel: RelationKind,
    /// The other term's ID.
    pub term: uuid::Uuid,
    /// The other term's project, for `same_as_in` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<uuid::Uuid>,
}

/// What a relation says: this term is a kind of, or part of, another term in the same
/// project, or the same concept as a term in another project of the organization.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    KindOf,
    PartOf,
    SameAsIn,
}

impl RelationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KindOf => "kind_of",
            Self::PartOf => "part_of",
            Self::SameAsIn => "same_as_in",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "kind_of" => Some(Self::KindOf),
            "part_of" => Some(Self::PartOf),
            "same_as_in" => Some(Self::SameAsIn),
            _ => None,
        }
    }
    /// How a reader says it: "a kind of", "part of", "the same as".
    pub fn phrase(self) -> &'static str {
        match self {
            Self::KindOf => "a kind of",
            Self::PartOf => "part of",
            Self::SameAsIn => "the same as",
        }
    }
}

impl Relation {
    /// Whether the relation has the shape its kind needs: `same_as_in` names another
    /// project, the others name none.
    pub fn well_formed(&self) -> bool {
        (self.rel == RelationKind::SameAsIn) == self.project.is_some()
    }
}

pub const TERM_KIND: &str = "term";
pub const MAX_ALIASES: usize = 10;
pub const MAX_NAME: usize = 64;
pub const MAX_DEFINITION: usize = 600;
pub const MAX_RELATIONS: usize = 10;
pub const MAX_INSTRUCTION: usize = 300;

pub fn is_term(kind: &str) -> bool {
    kind.eq_ignore_ascii_case(TERM_KIND)
}

/// `supabuild.revises: <documentId>`: this proposal is a pending version of that accepted
/// document, not a document of its own (`acceptance` folds it in on accept).
pub const REVISES: &str = "revises";

/// `supabuild.change_note`: why this version changed, in a line or a few. Each change writes its
/// own and replaces the one before, so `rationale` keeps saying why the document exists and the
/// version history says why each version changed (decision 8712dcff).
pub const CHANGE_NOTE: &str = "change_note";

/// The version's own change note, if it has one.
pub fn change_note(content: &str) -> Option<String> {
    let (meta, _) = split(content).ok()?;
    meta.get(EXTENSION)?
        .get(CHANGE_NOTE)?
        .as_str()
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .map(str::to_owned)
}

/// Concrete runtime signals that trigger a lesson during work (`triggers:` or
/// extension `triggers:`). Optional; older lessons get deterministic extraction in
/// `lesson_index.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Triggers {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
}

impl Triggers {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.errors.is_empty() && self.commands.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct Concept {
    pub kind: String,
    pub title: String,
    pub status: Option<Status>,
    pub applies_to: Vec<String>,
    /// Members (user IDs) the proposal asks to decide. Empty: every member who may approve.
    /// Naming someone only routes the request; it grants no approve permission.
    pub deciders: Vec<String>,
    pub links: Vec<Link>,
    pub rationale: Option<String>,
    /// Stable capture identity of a lesson's source correction or outcome.
    pub capture_id: Option<String>,
    /// Source event/evidence references a lesson or term was derived from.
    pub sources: Vec<String>,
    /// Present on a well-formed `type: term` document.
    pub term: Option<TermSpec>,
    /// `recorded: YYYY-MM-DD` on a lesson: when it was learned, so selection lists
    /// the newest of equally matching lessons first. As written; never trusted as a date.
    pub recorded: Option<String>,
    /// Optional explicit triggers (`paths`, `errors`, `commands`) for just-in-time lesson lookup.
    pub triggers: Triggers,
    pub body: String,
}

/// Lessons and methods are applied to delivery by scope, not as decisions.
pub fn is_method_like(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("method") || is_lesson(kind)
}

pub const LESSON_KIND: &str = "lesson";

/// A lesson: what cost time once, written so the next work avoids it. It applies without an
/// accept (reference standing) as a lesson to know; only an accepted one binds like a method.
pub fn is_lesson(kind: &str) -> bool {
    kind.eq_ignore_ascii_case(LESSON_KIND)
}

/// Where the agent kit kept lessons before they had their own type: `type: note` there reads
/// as a lesson, so every installation's older lessons move forward without a rewrite.
pub const LEGACY_LESSON_DIR: &str = "notes/lessons/";

/// The type a reader gives a document: its own, except an older kit lesson note.
pub fn effective_kind(path: &str, kind: &str) -> String {
    if kind.eq_ignore_ascii_case("note") && path.starts_with(LEGACY_LESSON_DIR) {
        LESSON_KIND.to_owned()
    } else {
        kind.to_owned()
    }
}

/// A scope is delivered by threads. Authors write the type in any case (`Scope`).
pub fn is_scope(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("scope")
}

/// Splits normalized content into its YAML frontmatter mapping and Markdown body.
pub fn split(content: &str) -> Result<(Mapping, String), &'static str> {
    let normalized = content.replace("\r\n", "\n");
    let rest = normalized
        .strip_prefix("---\n")
        .ok_or("OKF requires YAML frontmatter.")?;
    let (yaml, body) = rest
        .split_once("\n---\n")
        .or_else(|| rest.strip_suffix("\n---").map(|yaml| (yaml, "")))
        .ok_or("OKF frontmatter is not closed.")?;
    match serde_yaml::from_str::<Yaml>(yaml) {
        Ok(Yaml::Mapping(mapping)) => Ok((mapping, body.to_owned())),
        _ => Err("Invalid OKF YAML frontmatter."),
    }
}

fn strings(value: Option<&Yaml>) -> Vec<String> {
    match value {
        Some(Yaml::String(one)) => vec![one.trim().to_owned()],
        Some(Yaml::Sequence(many)) => many
            .iter()
            .filter_map(Yaml::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

pub fn parse(content: &str) -> Result<Concept, &'static str> {
    let (meta, body) = split(content)?;
    let kind = meta
        .get("type")
        .and_then(Yaml::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or("OKF concept frontmatter requires a nonempty type.")?
        .to_owned();
    let title = meta
        .get("title")
        .and_then(Yaml::as_str)
        .map(str::to_owned)
        .or_else(|| {
            body.lines()
                .find_map(|l| l.strip_prefix("# ").map(|t| t.trim().to_owned()))
        })
        .unwrap_or_default();
    let ext = meta.get(EXTENSION).and_then(Yaml::as_mapping);
    let field = |key: &str| ext.and_then(|e| e.get(key));
    let status = match field("status").and_then(Yaml::as_str) {
        Some(s) => Some(Status::parse(s).ok_or("Unknown supabuild.status.")?),
        None => None,
    };
    let mut links = Vec::new();
    if let Some(Yaml::Sequence(items)) = field("links") {
        for item in items {
            let rel = item.get("rel").and_then(Yaml::as_str).map(str::trim);
            let target = item.get("target").and_then(Yaml::as_str).map(str::trim);
            let cardinality = match item.get("cardinality").and_then(Yaml::as_str) {
                Some(c) => {
                    Some(Cardinality::parse(c.trim()).ok_or("Link cardinality is one or many.")?)
                }
                None => None,
            };
            match (rel, target) {
                (Some(rel), Some(target))
                    if valid_rel(rel) && !target.is_empty() && target.len() <= 512 =>
                {
                    links.push(Link {
                        rel: rel.to_owned(),
                        target: target.to_owned(),
                        cardinality,
                    })
                }
                _ => return Err("Each supabuild.links entry needs a rel and a target."),
            }
        }
    }
    let supersedes = strings(field("supersedes"));
    for target in &supersedes {
        links.push(Link {
            rel: "supersedes".into(),
            target: target.clone(),
            cardinality: None,
        });
    }
    // A pending version of an accepted document: accepting it writes it into that document.
    for target in strings(field(REVISES)) {
        links.push(Link {
            rel: REVISES.into(),
            target,
            cardinality: None,
        });
    }
    for target in markdown_links(&body) {
        links.push(Link {
            rel: "references".into(),
            target,
            cardinality: None,
        });
    }
    let term = if is_term(&kind) {
        field("term").and_then(|t| term_spec(t).ok())
    } else {
        None
    };
    let triggers = parse_triggers(field("triggers").or_else(|| meta.get("triggers")));
    Ok(Concept {
        kind,
        title,
        status,
        applies_to: strings(field("applies_to")),
        deciders: strings(field("deciders")),
        links,
        rationale: field("rationale").and_then(Yaml::as_str).map(str::to_owned),
        capture_id: field("capture_id")
            .and_then(Yaml::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned),
        sources: strings(field("source")),
        term,
        recorded: field("recorded")
            .and_then(|v| match v {
                Yaml::String(s) => Some(s.trim().to_owned()),
                other => serde_yaml::to_string(other)
                    .ok()
                    .map(|s| s.trim().to_owned()),
            })
            .filter(|r| !r.is_empty() && r.len() <= 32),
        triggers,
        body,
    })
}

fn parse_triggers(value: Option<&Yaml>) -> Triggers {
    let Some(map) = value.and_then(Yaml::as_mapping) else {
        return Triggers::default();
    };
    let take = |key: &str| {
        strings(map.get(key))
            .into_iter()
            .filter(|item| item.len() <= 200)
            .take(16)
            .collect()
    };
    Triggers {
        paths: take("paths"),
        errors: take("errors"),
        commands: take("commands"),
    }
}

/// The term a `type: term` document declares, or why it is malformed. Publication
/// refuses malformed terms; readers skip them.
pub fn term(content: &str) -> Result<TermSpec, &'static str> {
    let (meta, _) = split(content)?;
    let spec = meta
        .get(EXTENSION)
        .and_then(Yaml::as_mapping)
        .and_then(|e| e.get("term"))
        .ok_or("A term needs supabuild.term.")?;
    term_spec(spec)
}

fn term_spec(value: &Yaml) -> Result<TermSpec, &'static str> {
    let map = value
        .as_mapping()
        .ok_or("supabuild.term must be a mapping.")?;
    let text = |key: &str| {
        map.get(key)
            .and_then(Yaml::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let preferred = text("preferred").ok_or("A term needs supabuild.term.preferred.")?;
    let definition = text("definition").ok_or("A term needs supabuild.term.definition.")?;
    let origin = match text("origin") {
        Some(o) => Origin::parse(&o).ok_or("supabuild.term.origin is seed, learned or human.")?,
        None => Origin::Human,
    };
    let mut avoid = Vec::new();
    if let Some(Yaml::Sequence(items)) = map.get("avoid") {
        for item in items {
            let (name, reason) = match item {
                Yaml::String(name) => (name.trim().to_owned(), String::new()),
                Yaml::Mapping(entry) => (
                    entry
                        .get("name")
                        .and_then(Yaml::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                    entry
                        .get("reason")
                        .and_then(Yaml::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                ),
                _ => return Err("Each supabuild.term.avoid entry is a name or {name, reason}."),
            };
            if name.is_empty() {
                return Err("Each supabuild.term.avoid entry needs a name.");
            }
            avoid.push(Avoid { name, reason });
        }
    }
    let aliases = strings(map.get("aliases"));
    let names = std::iter::once(&preferred)
        .chain(&aliases)
        .chain(avoid.iter().map(|a| &a.name));
    if aliases.len() > MAX_ALIASES
        || names
            .into_iter()
            .any(|n| n.chars().count() > MAX_NAME || n.contains('\n'))
        || definition.chars().count() > MAX_DEFINITION
    {
        return Err(
            "A term has at most 10 aliases, names of at most 64 characters, and a definition of at most 600.",
        );
    }
    let mut relations = Vec::new();
    if let Some(Yaml::Sequence(items)) = map.get("relations") {
        for item in items {
            let entry = item
                .as_mapping()
                .ok_or("Each supabuild.term.relations entry is {rel, term, project}.")?;
            let field = |key: &str| entry.get(key).and_then(Yaml::as_str).map(str::trim);
            let relation = Relation {
                rel: field("rel")
                    .and_then(RelationKind::parse)
                    .ok_or("A term relation's rel is kind_of, part_of or same_as_in.")?,
                term: field("term")
                    .and_then(|t| t.parse().ok())
                    .ok_or("A term relation needs the other term's id.")?,
                project: match field("project") {
                    Some(p) => Some(
                        p.parse()
                            .map_err(|_| "A term relation's project is an id.")?,
                    ),
                    None => None,
                },
            };
            if !relation.well_formed() {
                return Err("Only a same_as_in relation names another project, and it must.");
            }
            if !relations.contains(&relation) {
                relations.push(relation);
            }
        }
    }
    let instruction = text("instruction");
    if relations.len() > MAX_RELATIONS
        || instruction
            .as_deref()
            .is_some_and(|i| i.chars().count() > MAX_INSTRUCTION)
    {
        return Err(
            "A term has at most 10 relations and an instruction of at most 300 characters.",
        );
    }
    Ok(TermSpec {
        origin,
        preferred,
        aliases,
        avoid,
        definition,
        identity: text("identity"),
        states: strings(map.get("states")),
        represents: strings(map.get("represents")),
        relations,
        instruction,
    })
}

/// Every name the term answers to, preferred first.
impl TermSpec {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.preferred.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
}

fn valid_rel(rel: &str) -> bool {
    !rel.is_empty()
        && rel.len() <= 64
        && rel
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-')
}

/// Relative Markdown links to other concepts become untyped `references` edges.
fn markdown_links(body: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("](") {
        rest = &rest[start + 2..];
        let Some(end) = rest.find(')') else { break };
        let target = rest[..end].split('#').next().unwrap_or("").trim();
        if target.ends_with(".md") && !target.contains("://") && !found.iter().any(|f| f == target)
        {
            found.push(target.to_owned());
        }
        rest = &rest[end..];
    }
    found
}

/// Resolves a written target to a path relative to the bundle root.
pub fn resolve_path(from: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        from.rsplit_once('/')
            .map(|(dir, _)| dir.split('/').collect())
            .unwrap_or_default()
    };
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// The paths a written link target can name, nearest first: relative to the linking
/// document, then from the bundle root. `references/x.md` written in `decisions/y.md`
/// names `decisions/references/x.md` if that exists, otherwise `references/x.md`.
pub fn link_paths(from: &str, target: &str) -> impl Iterator<Item = String> {
    let relative = resolve_path(from, target);
    let root = resolve_path("", target).filter(|root| relative.as_ref() != Some(root));
    relative.into_iter().chain(root)
}

pub fn target_id(target: &str) -> Option<Uuid> {
    Uuid::parse_str(target).ok()
}

/// Rewrites only System-managed lifecycle fields, preserving all other frontmatter.
pub fn with_lifecycle(
    content: &str,
    status: Status,
    fields: &[(&str, Yaml)],
) -> Result<String, &'static str> {
    let (mut meta, body) = split(content)?;
    let key = Yaml::String(EXTENSION.into());
    let mut ext = meta
        .get(&key)
        .and_then(Yaml::as_mapping)
        .cloned()
        .unwrap_or_default();
    ext.insert("status".into(), Yaml::String(status.as_str().into()));
    for (name, value) in fields {
        ext.insert(Yaml::String((*name).into()), value.clone());
    }
    meta.insert(key, Yaml::Mapping(ext));
    compose(&meta, &body)
}

/// Encodes a frontmatter mapping and Markdown body as one OKF concept document.
pub fn compose(meta: &Mapping, body: &str) -> Result<String, &'static str> {
    let yaml = serde_yaml::to_string(meta).map_err(|_| "Could not encode frontmatter.")?;
    Ok(format!("---\n{yaml}---\n{body}"))
}
