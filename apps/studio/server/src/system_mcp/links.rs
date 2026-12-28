//! Studio links in tool results. Some steps belong to a person in Studio (accepting a
//! proposal, answering a thread that needs them), so a client needs the exact place to send
//! them. Links use the web app's hash routes on Studio's public origin and add no access:
//! opening one still requires the person's own sign-in and grants.
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

/// A Studio route on any origin: a thread, Change, Knowledge, Incident, Releases page, or an app preview.
/// Only these route shapes match, so other URLs and text that resembles one stay as written.
static STUDIO_LINK: LazyLock<Regex> = LazyLock::new(|| {
    const ID: &str = "[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}";
    Regex::new(&format!(
        r"(?P<origin>https?://[A-Za-z0-9.\-]+(?::[0-9]+)?)(?P<route>/threads/{ID}|/projects/{ID}/(?:changes|knowledge|incidents)/[A-Za-z0-9:%._\-]+|/?#(?:thread={ID}|knowledge&project={ID}|releases\?project={ID})|/sandbox-previews/open/{ID}/[0-9]+)"
    ))
    .expect("the Studio link pattern is valid")
});

/// Answer text with every Studio link on the instance's own origin. A Studio route on another
/// host is a link the model composed, so its origin is replaced with `origin` and the route
/// kept. The rest of the text, and every other URL, stays as written.
pub fn pin_origin(text: &str, origin: &str) -> String {
    let origin = origin.trim_end_matches('/');
    STUDIO_LINK
        .replace_all(text, |link: &Captures| {
            let seen = &link["origin"];
            let seen = if seen.eq_ignore_ascii_case(origin) {
                seen
            } else {
                origin
            };
            format!("{seen}{}", &link["route"])
        })
        .into_owned()
}

/// Validates that `origin` is a safe HTTP(S) origin with no whitespace or markdown-breaking
/// characters, returning it trimmed of trailing slashes.
pub(crate) fn validated_origin(origin: &str) -> Option<&str> {
    let trimmed = origin.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.contains(|c: char| {
            c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'')
        })
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    Some(trimmed)
}

/// Canonical top-level Settings pages in Hamster. Keep aligned with `SettingsPanel.tsx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    PersonalAgents,
    PersonalInference,
    PersonalSource,
    PersonalSecurity,
    InstanceAlerts,
    InstanceInference,
    InstanceSource,
    InstanceUpdates,
    InstanceWebSearch,
    InstanceNetworks,
    InstanceBuildProviders,
    InstanceSecrets,
    OrganizationAgents,
    OrganizationPeople,
    OrganizationSource,
    OrganizationUsage,
    OrganizationUnits,
    OrganizationProjects,
    OrganizationGroups,
    OrganizationRoles,
    OrganizationActivity,
    OrganizationSignIn,
}

impl SettingsPage {
    pub(crate) const fn hash(self) -> &'static str {
        match self {
            Self::PersonalAgents => "#settings/agents",
            Self::PersonalInference => "#settings/personal-inference",
            Self::PersonalSource => "#settings/personal-source",
            Self::PersonalSecurity => "#settings/security",
            Self::InstanceAlerts => "#settings/alerts",
            Self::InstanceInference => "#settings/instance-inference",
            Self::InstanceSource => "#settings/instance-source",
            Self::InstanceUpdates => "#settings/updates",
            Self::InstanceWebSearch => "#settings/web-search",
            Self::InstanceNetworks => "#settings/networks",
            Self::InstanceBuildProviders => "#settings/build-providers",
            Self::InstanceSecrets => "#settings/secrets",
            Self::OrganizationAgents => "#settings/organization-agents",
            Self::OrganizationPeople => "#settings/people",
            Self::OrganizationSource => "#settings/organization-source",
            Self::OrganizationUsage => "#settings/usage",
            Self::OrganizationUnits => "#settings/units",
            Self::OrganizationProjects => "#settings/projects",
            Self::OrganizationGroups => "#settings/groups",
            Self::OrganizationRoles => "#settings/roles",
            Self::OrganizationActivity => "#settings/activity",
            Self::OrganizationSignIn => "#settings/sign-in",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PersonalAgents => "Settings → Personal → Agents",
            Self::PersonalInference => "Settings → Personal → Inference",
            Self::PersonalSource => "Settings → Personal → Source",
            Self::PersonalSecurity => "Settings → Personal → Security",
            Self::InstanceAlerts => "Settings → Instance → Alerts",
            Self::InstanceInference => "Settings → Instance → Inference",
            Self::InstanceSource => "Settings → Instance → Source",
            Self::InstanceUpdates => "Settings → Instance → Updates",
            Self::InstanceWebSearch => "Settings → Instance → Web search",
            Self::InstanceNetworks => "Settings → Instance → Networks",
            Self::InstanceBuildProviders => "Settings → Instance → Build",
            Self::InstanceSecrets => "Settings → Instance → Secrets",
            Self::OrganizationAgents => "Settings → Organization → Agents",
            Self::OrganizationPeople => "Settings → Organization → People",
            Self::OrganizationSource => "Settings → Organization → Source",
            Self::OrganizationUsage => "Settings → Organization → Usage",
            Self::OrganizationUnits => "Settings → Organization → Business units",
            Self::OrganizationProjects => "Settings → Organization → Projects",
            Self::OrganizationGroups => "Settings → Organization → Groups",
            Self::OrganizationRoles => "Settings → Organization → Roles",
            Self::OrganizationActivity => "Settings → Organization → Activity",
            Self::OrganizationSignIn => "Settings → Organization → Sign-in",
        }
    }

    pub(crate) fn url(self, origin: &str) -> String {
        let origin = origin.trim_end_matches('/');
        format!("{origin}/{}", self.hash())
    }

    /// One tab of a settings page. The query stays on the hash the settings panel reads.
    pub(crate) fn tab_url(self, origin: &str, tab: &str) -> String {
        format!("{}?tab={tab}", self.url(origin))
    }
    /// The page as `organization` shows it, so Studio opens that organization rather than the last one used.
    pub(crate) fn organization_url(self, origin: &str, organization: Uuid) -> String {
        format!("{}?organization={organization}", self.url(origin))
    }
    pub(crate) fn control_url(self, origin: &str, control: &str) -> String {
        format!("{}?control={control}", self.url(origin))
    }
}

/// Canonical project-scoped Settings pages in Hamster. Keep aligned with `SettingsPanel.tsx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectSettingsPage {
    Source,
    Delivery,
    Dependencies,
    Build,
    Knowledge,
    Variables,
    Telemetry,
    Access,
}

impl ProjectSettingsPage {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Delivery => "delivery",
            Self::Dependencies => "dependencies",
            Self::Build => "build",
            Self::Knowledge => "knowledge",
            Self::Variables => "variables",
            Self::Telemetry => "telemetry",
            Self::Access => "access",
        }
    }

    pub(crate) fn url(self, origin: &str, project: Uuid) -> String {
        let origin = origin.trim_end_matches('/');
        format!("{origin}/#settings/projects/{project}/{}", self.id())
    }
}

/// `{origin}/#settings` or `{origin}/#settings/{page}`: a Settings page in Hamster.
pub(crate) fn settings(origin: &str, page: Option<SettingsPage>) -> String {
    match page {
        Some(page) => page.url(origin),
        None => format!("{}/#settings", origin.trim_end_matches('/')),
    }
}

/// `{origin}/#settings/projects/{project}/{page}`: a project-scoped Settings page in Hamster.
pub(crate) fn project_settings(origin: &str, project: Uuid, page: ProjectSettingsPage) -> String {
    page.url(origin, project)
}

const SETTINGS_LINK_ROUTES: &[(&str, &str)] = &[
    // Inference + sub-tabs (longest-match-first)
    (
        r"Instance(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Models",
        "#settings/instance-inference?tab=models",
    ),
    (
        r"Instance(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Connections",
        "#settings/instance-inference?tab=connections",
    ),
    (
        r"Instance(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference",
        "#settings/instance-inference",
    ),
    (
        r"Personal(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Models",
        "#settings/personal-inference?tab=models",
    ),
    (
        r"Personal(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference[ \t]*(?:→|->|>)[ \t]*Connections",
        "#settings/personal-inference?tab=connections",
    ),
    (
        r"Personal(?:[ \t]*(?:→|->|>)[ \t]*|[ \t]+)Inference",
        "#settings/personal-inference",
    ),
    // Personal
    (
        r"Personal[ \t]*(?:→|->|>)[ \t]*Profile",
        "#settings/profile",
    ),
    (
        r"Personal[ \t]*(?:→|->|>)[ \t]*Appearance",
        "#settings/appearance",
    ),
    (
        r"Personal[ \t]*(?:→|->|>)[ \t]*Security",
        "#settings/security",
    ),
    (
        r"Personal[ \t]*(?:→|->|>)[ \t]*Agents[ \t]*(?:→|->|>)[ \t]*Webhook",
        "#settings/agents",
    ),
    (r"Personal[ \t]*(?:→|->|>)[ \t]*Agents", "#settings/agents"),
    (
        r"Personal[ \t]*(?:→|->|>)[ \t]*Source",
        "#settings/personal-source",
    ),
    (r"Agents[ \t]*(?:→|->|>)[ \t]*Webhook", "#settings/agents"),
    (r"Agents", "#settings/agents"),
    // Organization
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Agents",
        "#settings/organization-agents",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Source",
        "#settings/organization-source",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*People",
        "#settings/people",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Sign-in",
        "#settings/sign-in",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Business[ \t]+units",
        "#settings/units",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Projects",
        "#settings/projects",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Groups",
        "#settings/groups",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Roles",
        "#settings/roles",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Activity",
        "#settings/activity",
    ),
    (
        r"Organization[ \t]*(?:→|->|>)[ \t]*Usage",
        "#settings/usage",
    ),
    // Instance
    (r"Instance[ \t]*(?:→|->|>)[ \t]*Alerts", "#settings/alerts"),
    (
        r"Instance[ \t]*(?:→|->|>)[ \t]*Networks",
        "#settings/networks",
    ),
    (
        r"Instance[ \t]*(?:→|->|>)[ \t]*Web[ \t]+search",
        "#settings/web-search",
    ),
    (
        r"Instance[ \t]*(?:→|->|>)[ \t]*Source",
        "#settings/instance-source",
    ),
    (
        r"Instance[ \t]*(?:→|->|>)[ \t]*Build",
        "#settings/build-providers",
    ),
    (
        r"Instance[ \t]*(?:→|->|>)[ \t]*Updates",
        SettingsPage::InstanceUpdates.hash(),
    ),
    (
        r"Instance[ \t]*(?:→|->|>)[ \t]*Secrets",
        "#settings/secrets",
    ),
];

static SETTINGS_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    let branches: Vec<String> = SETTINGS_LINK_ROUTES
        .iter()
        .map(|(tail, _)| format!(r"(\bSettings[ \t]*(?:→|->|>)[ \t]*{tail}\b)"))
        .collect();
    Regex::new(&format!("(?i)(?:{})", branches.join("|")))
        .expect("the Settings path pattern is valid")
});

fn parse_fence_open(line: &str) -> Option<(u8, usize)> {
    let trimmed = line
        .strip_prefix("   ")
        .or_else(|| line.strip_prefix("  "))
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line);
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let rest = &trimmed[count..];
    if first == b'`' && rest.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_fence_close(line: &str, fence_char: u8, fence_len: usize) -> bool {
    let trimmed = line
        .strip_prefix("   ")
        .or_else(|| line.strip_prefix("  "))
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line);
    let count = trimmed.bytes().take_while(|&b| b == fence_char).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

fn find_inline_code_end(bytes: &[u8], start: usize) -> Option<usize> {
    let ticks = bytes[start..].iter().take_while(|&&b| b == b'`').count();
    let mut i = start + ticks;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn find_markdown_link_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'`' => {
                if let Some(end) = find_inline_code_end(bytes, i) {
                    i = end;
                } else {
                    i += bytes[i..].iter().take_while(|&&b| b == b'`').count();
                }
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if depth != 0 || i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'(' => {
            let mut j = i + 1;
            let mut parens = 1usize;
            while j < bytes.len() && parens > 0 {
                match bytes[j] {
                    b'\\' if j + 1 < bytes.len() => j += 2,
                    b'(' => {
                        parens += 1;
                        j += 1;
                    }
                    b')' => {
                        parens -= 1;
                        j += 1;
                    }
                    b'\n' if bytes.get(j + 1) == Some(&b'\n') => return None,
                    _ => j += 1,
                }
            }
            (parens == 0).then_some(j)
        }
        b'[' => {
            let mut j = i + 1;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' if j + 1 < bytes.len() => j += 2,
                    b'[' | b'\n' => return None,
                    b']' => return Some(j + 1),
                    _ => j += 1,
                }
            }
            None
        }
        _ => None,
    }
}

fn find_autolink_end(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start + 1..];
    let close = rest.find('>')?;
    let inner = &rest[..close];
    if inner.is_empty() || inner.contains(|c: char| c.is_whitespace() || c == '<') {
        return None;
    }
    let lower = inner.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        Some(start + 1 + close + 1)
    } else {
        None
    }
}

/// Every Settings path `plain` names, in order, with the route of its page.
fn settings_paths(plain: &str) -> impl Iterator<Item = (regex::Match<'_>, &'static str)> {
    SETTINGS_PATH_RE.captures_iter(plain).filter_map(|caps| {
        let hash = caps
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, m)| m.map(|_| SETTINGS_LINK_ROUTES[idx - 1].1))?;
        Some((caps.get(0)?, hash))
    })
}

fn linkify_plain_settings(plain: &str, origin: &str, out: &mut String) {
    let mut last = 0;
    for (path, hash) in settings_paths(plain) {
        out.push_str(&plain[last..path.start()]);
        out.push_str(&format!("[{}]({origin}/{hash})", path.as_str()));
        last = path.end();
    }
    out.push_str(&plain[last..]);
}

/// The Settings pages `text` names, in order, as a failed ask's `failure.settings` names its
/// page: `label` is the page's words in the text and `url` its address on `origin`.
fn settings_links(text: &str, origin: &str) -> Vec<Value> {
    let Some(origin) = validated_origin(origin) else {
        return Vec::new();
    };
    settings_paths(text)
        .map(|(path, hash)| json!({"label": path.as_str(), "url": format!("{origin}/{hash}")}))
        .collect()
}

fn linkify_inline_markdown(chunk: &str, plain: &dyn Fn(&str, &mut String), out: &mut String) {
    let bytes = chunk.as_bytes();
    let mut i = 0;
    let mut plain_start = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                if let Some(end) = find_inline_code_end(bytes, i) {
                    plain(&chunk[plain_start..i], out);
                    out.push_str(&chunk[i..end]);
                    i = end;
                    plain_start = end;
                } else {
                    i += bytes[i..].iter().take_while(|&&b| b == b'`').count();
                }
            }
            b'[' => {
                if let Some(end) = find_markdown_link_end(bytes, i) {
                    plain(&chunk[plain_start..i], out);
                    out.push_str(&chunk[i..end]);
                    i = end;
                    plain_start = end;
                } else {
                    i += 1;
                }
            }
            b'<' => {
                if let Some(end) = find_autolink_end(chunk, i) {
                    plain(&chunk[plain_start..i], out);
                    out.push_str(&chunk[i..end]);
                    i = end;
                    plain_start = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    plain(&chunk[plain_start..], out);
}

/// Deterministically hyperlinks bare canonical `Settings → ...` breadcrumb paths in Markdown prose
/// to `{origin}/#settings/...`, skipping fenced code blocks, inline code spans, existing Markdown
/// links, and autolinks. Project-scoped paths (`Settings → Project → ...`) are intentionally left
/// untouched because they require a project UUID.
pub fn linkify_settings(text: &str, origin: &str) -> String {
    let Some(origin) = validated_origin(origin) else {
        return text.to_owned();
    };
    map_plain_markdown(text, &|plain, out| {
        linkify_plain_settings(plain, origin, out)
    })
}

/// Rewrites only the plain prose of Markdown `text` with `plain`: fenced code blocks, inline code
/// spans, existing Markdown links and autolinks pass through unchanged, so a link never nests.
fn map_plain_markdown(text: &str, plain: &dyn Fn(&str, &mut String)) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(u8, usize)> = None;
    let mut plain_buf = String::new();
    for line in text.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        if let Some((fence_char, fence_len)) = fence {
            out.push_str(line);
            if is_fence_close(stripped, fence_char, fence_len) {
                fence = None;
            }
        } else if let Some(opened) = parse_fence_open(stripped) {
            if !plain_buf.is_empty() {
                linkify_inline_markdown(&plain_buf, plain, &mut out);
                plain_buf.clear();
            }
            out.push_str(line);
            fence = Some(opened);
        } else {
            plain_buf.push_str(line);
        }
    }
    if !plain_buf.is_empty() {
        linkify_inline_markdown(&plain_buf, plain, &mut out);
    }
    out
}

/// How a delivery question names the project's Source settings page: "the project's Source
/// settings" in any case, or a bare "Source settings" that [`names_the_page`] accepts. The
/// sandbox knows no Studio address, so Studio links these words where it knows the thread's
/// project, whether the model kept the sandbox's sentence word for word or put it in its own words.
static SOURCE_SETTINGS_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?i:the project['’]s source settings)\b|\bSource settings\b")
        .expect("valid regex")
});

/// Whether a [`SOURCE_SETTINGS_WORDS`] match names the project's page. A bare "Source settings"
/// does only straight after "in" or "open" ("in Source settings", "Open Source settings"): after
/// a possessive ("the instance's"), an article ("the Source settings of GitHub") or a breadcrumb
/// arrow it names another page.
fn names_the_page(before: &str, found: &str) -> bool {
    if !found.starts_with("Source") {
        return true;
    }
    let previous = before
        .trim_end()
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("");
    before.ends_with(' ')
        && (previous.eq_ignore_ascii_case("in") || previous.eq_ignore_ascii_case("open"))
}

/// [`linkify_settings`] for a delivery question, which may also link the one project-scoped
/// page the sandbox names: [`SOURCE_SETTINGS_WORDS`] becomes a link to `project`'s Source
/// settings. Settings breadcrumbs ("Settings → Instance → Source") are linked first and keep their
/// own pages. Words already inside a link, or in code, are left as they are.
pub(crate) fn linkify_delivery_question(text: &str, origin: &str, project: Uuid) -> String {
    let Some(base) = validated_origin(origin) else {
        return text.to_owned();
    };
    let url = crate::source::readiness::settings_url(base, project);
    let with_breadcrumbs = linkify_settings(text, base);
    map_plain_markdown(&with_breadcrumbs, &|plain, out| {
        let mut last = 0;
        for found in SOURCE_SETTINGS_WORDS.find_iter(plain) {
            if !names_the_page(&plain[..found.start()], found.as_str()) {
                continue;
            }
            out.push_str(&plain[last..found.start()]);
            out.push_str(&format!("[{}]({url})", found.as_str()));
            last = found.end();
        }
        out.push_str(&plain[last..]);
    })
}

/// `{origin}/projects/{project}/knowledge/{id}`: the document's current version. A link never pins
/// a revision: the page's version history makes a link to one version on purpose.
pub(crate) fn document(origin: &str, project: Uuid, id: &str) -> String {
    format!("{origin}/projects/{project}/knowledge/{id}")
}

/// `{origin}/#knowledge&project=…`: the project's Knowledge page, where a person reviews
/// proposals. `origin` is `Config::origin`.
pub fn knowledge_page(origin: &str, project: Uuid) -> String {
    format!("{origin}/#knowledge&project={project}")
}

/// `{origin}/threads/{id}`: the thread's page in Studio.
pub(crate) fn thread(origin: &str, id: &str) -> String {
    format!("{origin}/threads/{id}")
}

/// `{origin}/threads/{thread_id}?doc={doc_id}`: a document opened in the context of its thread.
pub(crate) fn thread_document(origin: &str, thread_id: &str, doc_id: &str) -> String {
    format!("{origin}/threads/{thread_id}?doc={doc_id}")
}

/// `{origin}/#signals&view=incidents&project=…`: a project's Signals incidents.
pub(crate) fn signals_incidents(origin: &str, project: Uuid) -> String {
    format!("{origin}/#signals&view=incidents&project={project}")
}

/// `{origin}/#signals&view=issues&signal=…&project=…`: one Signals issue's page.
pub(crate) fn signals_issue(origin: &str, project: Uuid, id: &str) -> String {
    format!("{origin}/#signals&view=issues&signal={id}&project={project}")
}

/// `{origin}/projects/{project}/incidents/{id}`: one incident's page in Studio.
pub(crate) fn incident(origin: &str, project: Uuid, id: &str) -> String {
    format!(
        "{origin}/projects/{project}/incidents/{}",
        super::tools::percent_encode(id)
    )
}

/// `{origin}/projects/{project}/changes/{id}`: one source change in the project's Releases,
/// where a person reviews and approves it.
pub(crate) fn change(origin: &str, project: Uuid, id: &str) -> String {
    format!(
        "{origin}/projects/{project}/changes/{}",
        super::tools::percent_encode(id).replace("%3A", ":")
    )
}

/// Project status supplies authorized Studio paths. MCP clients open them
/// from a different origin and need the full URL.
pub(super) fn verdict(change: &mut Value, origin: &str) {
    let Some(status) = change.get_mut("verdict").filter(|value| value.is_object()) else {
        return;
    };
    let absolute = |value: &mut Value| {
        if let Some(path) = value.as_str() {
            *value = if path.starts_with('/') && !path.starts_with("//") && !path.contains('\\') {
                json!(format!("{origin}{path}"))
            } else {
                Value::Null
            };
        }
    };
    for row in status
        .get_mut("obligations")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        for path in ["/evidence_url", "/source/url"] {
            if let Some(url) = row.pointer_mut(path) {
                absolute(url);
            }
        }
    }
    for path in ["/mode/settings_url", "/merge/follow_up_thread/url"] {
        if let Some(url) = status.pointer_mut(path) {
            absolute(url);
        }
    }
    for item in status
        .get_mut("screenshots")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(url) = item.get_mut("url") {
            absolute(url);
        }
    }
}

/// A change id a thread's status names, rebuilt from its parts: `thread:<uuid>`,
/// `submission:<uuid>` or `github:<repositoryId>:<number>`.
fn thread_change(value: &Value) -> Option<String> {
    let (kind, id) = value.as_str()?.split_once(':')?;
    match kind {
        "thread" if id.contains(':') => {
            let (thread, repository) = id.split_once(':')?;
            Some(format!(
                "thread:{}:{}",
                Uuid::parse_str(thread).ok()?,
                Uuid::parse_str(repository).ok()?
            ))
        }
        "thread" | "submission" => Some(format!("{kind}:{}", Uuid::parse_str(id).ok()?)),
        "github" => {
            let (repository, number) = id.split_once(':')?;
            let repository = repository.parse::<i64>().ok().filter(|id| *id > 0)?;
            let number = number.parse::<u64>().ok().filter(|number| *number > 0)?;
            Some(format!("github:{repository}:{number}"))
        }
        _ => None,
    }
}

/// Links each thread the overlap check names (decision 144ffc24), wherever a result carries it:
/// `overlaps`, `related` and `join` themselves, the same under `overlap` on a join, a knowledge
/// context or a thread receipt, and `existingThread` on a paused thread open.
fn link_overlaps(result: &mut Value, origin: &str) {
    for pointer in [
        "/overlaps",
        "/related",
        "/join",
        "/overlap/overlaps",
        "/overlap/related",
        "/overlap/join",
        "/existingThread",
    ] {
        let Some(found) = result.pointer_mut(pointer) else {
            continue;
        };
        let items: Vec<&mut Value> = if found.is_object() {
            vec![found]
        } else if let Some(items) = found.as_array_mut() {
            items.iter_mut().collect()
        } else {
            continue;
        };
        for item in items {
            if let Some(id) = item["threadId"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                item["studioUrl"] = json!(thread(origin, &id.to_string()));
            }
        }
    }
}

/// Adds `studioUrl` to each document or thread a successful result of this Studio operation
/// names. Only IDs that parse as UUIDs are linked, so a result's text can never shape a link.
pub fn annotate(operation: &str, result: &mut Value, origin: &str, project: Uuid) {
    let origin = origin.trim_end_matches('/');
    link_overlaps(result, origin);
    let uuid = |value: &Value| {
        value
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(|id| id.to_string())
    };
    let link_document = |item: &mut Value| {
        if let Some(id) = uuid(&item["id"]) {
            item["studioUrl"] = json!(document(origin, project, &id));
        }
    };
    match operation {
        "knowledge.create" | "knowledge.revise" | "knowledge.amend" | "knowledge.attach" => {
            if let Some(id) = uuid(&result["documentId"]) {
                result["studioUrl"] = json!(document(origin, project, &id));
            }
            // The thread a document was put on (`knowledge_files/thread.rs`).
            let on = if operation == "knowledge.attach" {
                Some(&mut *result)
            } else {
                result.get_mut("thread")
            };
            if let Some(on) = on
                && let Some(id) = uuid(&on["threadId"])
            {
                on["threadUrl"] = json!(thread(origin, &id));
            }
        }
        "knowledge.get" => {
            if let Some(document) = result.get_mut("document") {
                link_document(document);
            }
        }
        "knowledge.search" | "knowledge.list" => {
            let key = if operation == "knowledge.search" {
                "results"
            } else {
                "documents"
            };
            for item in result[key].as_array_mut().into_iter().flatten() {
                link_document(item);
            }
        }
        "team.get" => {
            let Some(id) = uuid(&result["threadId"]) else {
                return;
            };
            result["studioUrl"] = json!(thread(origin, &id));
            // What the thread waits for can name Settings pages, as a thread without a model
            // does. The message stays as written, and its pages are links beside it.
            if let Some(waiting) = result.pointer_mut("/attention/waitingFor") {
                let pages = settings_links(waiting["message"].as_str().unwrap_or_default(), origin);
                if !pages.is_empty() {
                    waiting["settings"] = json!(pages);
                }
            }
            for item in result["knowledge"].as_array_mut().into_iter().flatten() {
                if let Some(document_id) = uuid(&item["documentId"]) {
                    item["studioUrl"] = json!(document(origin, project, &document_id));
                }
            }
            if let Some(change_id) = thread_change(&result["sourceChange"]["id"]) {
                result["sourceChange"]["studioUrl"] = json!(change(origin, project, &change_id));
                verdict(&mut result["sourceChange"], origin);
            }
            if let Some(changes) = result["sourceChanges"].as_array_mut() {
                for item in changes {
                    if let Some(change_id) = thread_change(&item["id"]) {
                        item["studioUrl"] = json!(change(origin, project, &change_id));
                        verdict(item, origin);
                    }
                }
            }
            // A walkthrough image is never a link the model could render: ChatGPT gates an
            // image URL OpenAI hasn't seen in public, and the image needs a Studio session. The
            // image blocks and the card's widget-only data carry the images instead.
            for shot in result["screenshots"].as_array_mut().into_iter().flatten() {
                if let Some(shot) = shot.as_object_mut() {
                    shot.remove("path");
                }
            }
            // An app preview opens only where Studio's thread page offers it: running, and
            // the member may open it.
            for preview in result["previews"].as_array_mut().into_iter().flatten() {
                if preview["active"] == true
                    && preview["canOpen"] == true
                    && let Some(port) = preview["port"]
                        .as_u64()
                        .filter(|port| (1024..=65535).contains(port))
                {
                    preview["url"] = json!(format!("{origin}/sandbox-previews/open/{id}/{port}"));
                }
            }
        }
        "threads.join" => {
            if let Some(id) = uuid(&result["threadId"]) {
                result["studioUrl"] = json!(thread(origin, &id));
            }
        }
        "threads.list" => {
            let items = match result {
                Value::Array(items) => Some(items),
                other => other["threads"].as_array_mut(),
            };
            for item in items.into_iter().flatten() {
                if let Some(id) = uuid(&item["id"]) {
                    item["studioUrl"] = json!(thread(origin, &id));
                }
                for artifact in item["records"]["artifacts"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                {
                    review_not_standing(artifact);
                }
            }
        }
        _ => {}
    }
}

/// A thread artifact's `status` is its review in Studio (`draft` while nobody was asked to
/// review it), not the document's standing: an agent read "draft" on a lesson as knowledge
/// still to decide. The read names it `review` (`none`, `pending` or `approved`); the document's
/// standing is on `read knowledge/<documentId>`.
fn review_not_standing(artifact: &mut Value) {
    let Some(fields) = artifact.as_object_mut() else {
        return;
    };
    if let Some(status) = fields.remove("status") {
        let review = if status == "draft" {
            json!("none")
        } else {
            status
        };
        fields.insert("review".into(), review);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://studio.example/";

    #[test]
    fn overlaps_related_work_and_the_thread_to_join_link_to_their_threads() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut got = json!({"threadId":null,"existingThread":{"threadId":b},"overlap":{"overlaps":[{"threadId":a}],"related":[{"threadId":b},{"threadId":"../evil"}],"join":{"threadId":a}},"related":[{"threadId":c}]});
        annotate("threads.overlaps", &mut got, ORIGIN, Uuid::new_v4());
        let url = |id: Uuid| json!(format!("https://studio.example/threads/{id}"));
        assert_eq!(got["overlap"]["overlaps"][0]["studioUrl"], url(a));
        assert_eq!(got["overlap"]["related"][0]["studioUrl"], url(b));
        assert!(got["overlap"]["related"][1].get("studioUrl").is_none());
        assert_eq!(got["overlap"]["join"]["studioUrl"], url(a));
        assert_eq!(got["existingThread"]["studioUrl"], url(b));
        assert_eq!(got["related"][0]["studioUrl"], url(c));
    }

    #[test]
    fn documents_and_threads_link_to_their_studio_pages() {
        let project = Uuid::new_v4();
        let (doc, rev, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut got = json!({"revision":rev,"document":{"id":doc,"path":"scopes/a.md"}});
        annotate("knowledge.get", &mut got, ORIGIN, project);
        assert_eq!(
            got["document"]["studioUrl"],
            format!("https://studio.example/projects/{project}/knowledge/{doc}")
        );
        let mut listed = json!({"revision":rev,"documents":[{"id":doc},{"id":"../evil"},{"id":other,"revision":other}]});
        annotate("knowledge.list", &mut listed, ORIGIN, project);
        assert!(
            listed["documents"][0]["studioUrl"]
                .as_str()
                .unwrap()
                .ends_with(&format!("/knowledge/{doc}"))
        );
        assert!(
            listed["documents"][1].get("studioUrl").is_none(),
            "only UUIDs are linked"
        );
        assert!(
            listed["documents"][2]["studioUrl"]
                .as_str()
                .unwrap()
                .ends_with(&format!("/knowledge/{other}"))
        );
        let mut created = json!({"documentId":doc,"path":"scopes/a.md","revision":rev});
        annotate("knowledge.create", &mut created, ORIGIN, project);
        assert_eq!(
            created["studioUrl"],
            format!("https://studio.example/projects/{project}/knowledge/{doc}")
        );
        let thread_id = Uuid::new_v4();
        let mut threads = json!([{"id":thread_id}]);
        annotate("threads.list", &mut threads, ORIGIN, project);
        assert_eq!(
            threads[0]["studioUrl"],
            format!("https://studio.example/threads/{thread_id}")
        );
        assert_eq!(
            thread_document(
                "https://studio.example",
                &thread_id.to_string(),
                &doc.to_string()
            ),
            format!("https://studio.example/threads/{thread_id}?doc={doc}")
        );
        assert_eq!(
            pin_origin(
                &format!("https://wrong.example/threads/{thread_id}?doc={doc}"),
                ORIGIN
            ),
            format!("https://studio.example/threads/{thread_id}?doc={doc}")
        );
        assert_eq!(
            pin_origin(
                &format!("https://wrong.example/#thread={thread_id}&doc={doc}"),
                ORIGIN
            ),
            format!("https://studio.example/#thread={thread_id}&doc={doc}")
        );
        let shot = Uuid::new_v4();
        let mut status = json!({"threadId":thread_id,"screenshots":[{"id":shot,"index":0,"caption":"Saved plan","side":"after","path":format!("/api/v1/threads/{thread_id}/screenshots/{shot}")}],
            "previews":[{"port":5173,"active":true,"canOpen":true},{"port":3000,"active":false,"canOpen":true},{"port":4000,"active":true,"canOpen":false},{"port":80,"active":true,"canOpen":true}]});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(status["studioUrl"], threads[0]["studioUrl"]);
        // A walkthrough image is never a URL or path the model can render: only the card draws it.
        assert_eq!(
            status["screenshots"][0],
            json!({"id":shot,"index":0,"caption":"Saved plan","side":"after"})
        );
        assert_eq!(
            status["previews"][0]["url"],
            format!("https://studio.example/sandbox-previews/open/{thread_id}/5173")
        );
        for (index, why) in [
            (1, "stopped"),
            (2, "not the member's to open"),
            (3, "not an app port"),
        ] {
            assert!(status["previews"][index].get("url").is_none(), "{why}");
        }
        let mut untouched = json!({"id":doc});
        annotate("chief.get", &mut untouched, ORIGIN, project);
        assert!(untouched.get("studioUrl").is_none());
    }

    /// An agent reads why a thread waits as it is written, with each Settings page it names as a
    /// link beside it, in the form a failed ask's `failure.settings` has.
    #[test]
    fn a_thread_without_a_model_hands_an_agent_both_settings_pages() {
        let project = Uuid::new_v4();
        let message = format!(
            "Delivery execution failed: {} An authorized teammate can retry it.",
            studio_core::error::ModelRefusal::ThreadHasNoModel.sentence()
        );
        let mut status = json!({"threadId": Uuid::new_v4(),
            "attention": {"waitingFor": {"kind": "failed", "message": message}}});
        annotate("team.get", &mut status, ORIGIN, project);
        let waiting = &status["attention"]["waitingFor"];
        assert_eq!(waiting["message"], message);
        assert_eq!(
            waiting["settings"],
            json!([
                {"label": "Settings → Personal → Inference → Connections",
                    "url": "https://studio.example/#settings/personal-inference?tab=connections"},
                {"label": "Settings → Instance → Inference → Models",
                    "url": "https://studio.example/#settings/instance-inference?tab=models"},
            ])
        );
        for waiting in [
            json!(null),
            json!({"kind": "failed", "message": "It failed."}),
        ] {
            let mut status =
                json!({"threadId": Uuid::new_v4(), "attention": {"waitingFor": waiting}});
            annotate("team.get", &mut status, ORIGIN, project);
            assert_eq!(status["attention"]["waitingFor"], waiting);
        }
    }

    /// A thread's change links to its review in Releases; nothing else in the status
    /// shapes the link.
    #[test]
    fn a_thread_change_links_to_its_review() {
        let (project, thread_id, submission) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut status =
            json!({"threadId":thread_id,"sourceChange":{"id":format!("submission:{submission}")}});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(
            status["sourceChange"]["studioUrl"],
            format!("https://studio.example/projects/{project}/changes/submission:{submission}")
        );
        let mut status = json!({"threadId":thread_id,"sourceChange":{"id":"github:9:42"}});
        annotate("team.get", &mut status, ORIGIN, project);
        assert_eq!(
            status["sourceChange"]["studioUrl"],
            format!("https://studio.example/projects/{project}/changes/github:9:42")
        );
        for id in [
            json!("github:1:0"),
            json!("github:x:2"),
            json!("thread:../x"),
            json!("revision"),
            json!(1),
        ] {
            let mut status = json!({"threadId":thread_id,"sourceChange":{"id":id}});
            annotate("team.get", &mut status, ORIGIN, project);
            assert!(status["sourceChange"].get("studioUrl").is_none(), "{id}");
        }
        let mut unchanged = json!({"threadId":thread_id,"sourceChange":null});
        annotate("team.get", &mut unchanged, ORIGIN, project);
        assert!(unchanged["sourceChange"].is_null());
    }

    #[test]
    fn pin_origin_rewrites_only_studio_routes_on_another_host() {
        let (project, id) = (Uuid::new_v4(), Uuid::new_v4());
        let wrong = format!(
            "[a](https://wrong.example/threads/{id}) [b](http://wrong.dev:8080/projects/{project}/knowledge/{id}) [c](https://wrong.example/projects/{project}/changes/submission:{id}) [d](https://wrong.example/#thread={id}) [e](http://wrong.dev:8080/#knowledge&project={project}) [f](https://wrong.example/#releases?project={project}&change=x) https://wrong.example/sandbox-previews/open/{id}/5173"
        );
        let right = format!(
            "[a](https://studio.example/threads/{id}) [b](https://studio.example/projects/{project}/knowledge/{id}) [c](https://studio.example/projects/{project}/changes/submission:{id}) [d](https://studio.example/#thread={id}) [e](https://studio.example/#knowledge&project={project}) [f](https://studio.example/#releases?project={project}&change=x) https://studio.example/sandbox-previews/open/{id}/5173"
        );
        assert_eq!(pin_origin(&wrong, ORIGIN), right);
        assert_eq!(pin_origin(&right, "https://Studio.example/"), right);
        for text in [
            "plain prose with no link",
            "https://wrong.example/page#thread=abc",
            "https://wrong.example/docs/#thread=11111111-1111-1111-1111-111111111111",
            "wrong.example/#thread=11111111-1111-1111-1111-111111111111",
            "#thread=11111111-1111-1111-1111-111111111111",
        ] {
            assert_eq!(pin_origin(text, ORIGIN), text);
        }
    }

    #[test]
    fn a_thread_list_names_an_artifacts_review_not_draft() {
        let id = Uuid::new_v4();
        let mut result = json!([{"id":id.to_string(),"records":{"artifacts":[
            {"id":"a","kind":"document","status":"draft"},
            {"id":"b","kind":"decision","status":"pending"}]}}]);
        annotate("threads.list", &mut result, ORIGIN, Uuid::new_v4());
        let artifacts = &result[0]["records"]["artifacts"];
        assert_eq!(
            artifacts[0],
            json!({"id":"a","kind":"document","review":"none"})
        );
        assert_eq!(
            artifacts[1],
            json!({"id":"b","kind":"decision","review":"pending"})
        );
    }

    #[test]
    fn organization_pages_name_their_organization() {
        let organization = Uuid::nil();
        assert_eq!(
            SettingsPage::OrganizationUsage
                .organization_url("https://studio.example/", organization),
            format!("https://studio.example/#settings/usage?organization={organization}")
        );
    }

    #[test]
    fn settings_page_helpers_format_canonical_hashes_labels_and_urls() {
        let cases = [
            (
                SettingsPage::PersonalAgents,
                "#settings/agents",
                "Settings → Personal → Agents",
            ),
            (
                SettingsPage::PersonalInference,
                "#settings/personal-inference",
                "Settings → Personal → Inference",
            ),
            (
                SettingsPage::PersonalSource,
                "#settings/personal-source",
                "Settings → Personal → Source",
            ),
            (
                SettingsPage::PersonalSecurity,
                "#settings/security",
                "Settings → Personal → Security",
            ),
            (
                SettingsPage::InstanceAlerts,
                "#settings/alerts",
                "Settings → Instance → Alerts",
            ),
            (
                SettingsPage::InstanceInference,
                "#settings/instance-inference",
                "Settings → Instance → Inference",
            ),
            (
                SettingsPage::InstanceSource,
                "#settings/instance-source",
                "Settings → Instance → Source",
            ),
            (
                SettingsPage::InstanceUpdates,
                "#settings/updates",
                "Settings → Instance → Updates",
            ),
            (
                SettingsPage::InstanceWebSearch,
                "#settings/web-search",
                "Settings → Instance → Web search",
            ),
            (
                SettingsPage::InstanceNetworks,
                "#settings/networks",
                "Settings → Instance → Networks",
            ),
            (
                SettingsPage::InstanceBuildProviders,
                "#settings/build-providers",
                "Settings → Instance → Build",
            ),
            (
                SettingsPage::InstanceSecrets,
                "#settings/secrets",
                "Settings → Instance → Secrets",
            ),
            (
                SettingsPage::OrganizationAgents,
                "#settings/organization-agents",
                "Settings → Organization → Agents",
            ),
            (
                SettingsPage::OrganizationPeople,
                "#settings/people",
                "Settings → Organization → People",
            ),
            (
                SettingsPage::OrganizationSource,
                "#settings/organization-source",
                "Settings → Organization → Source",
            ),
            (
                SettingsPage::OrganizationUsage,
                "#settings/usage",
                "Settings → Organization → Usage",
            ),
            (
                SettingsPage::OrganizationUnits,
                "#settings/units",
                "Settings → Organization → Business units",
            ),
            (
                SettingsPage::OrganizationProjects,
                "#settings/projects",
                "Settings → Organization → Projects",
            ),
            (
                SettingsPage::OrganizationGroups,
                "#settings/groups",
                "Settings → Organization → Groups",
            ),
            (
                SettingsPage::OrganizationRoles,
                "#settings/roles",
                "Settings → Organization → Roles",
            ),
            (
                SettingsPage::OrganizationActivity,
                "#settings/activity",
                "Settings → Organization → Activity",
            ),
            (
                SettingsPage::OrganizationSignIn,
                "#settings/sign-in",
                "Settings → Organization → Sign-in",
            ),
        ];
        for (page, expected_hash, expected_label) in cases {
            assert_eq!(page.hash(), expected_hash);
            assert_eq!(page.label(), expected_label);
            assert_eq!(
                page.url("https://studio.example///"),
                format!("https://studio.example/{expected_hash}")
            );
            assert_eq!(
                settings(ORIGIN, Some(page)),
                format!("https://studio.example/{expected_hash}")
            );
        }
        assert_eq!(settings(ORIGIN, None), "https://studio.example/#settings");

        let project = Uuid::new_v4();
        for (page, expected_id) in [
            (ProjectSettingsPage::Source, "source"),
            (ProjectSettingsPage::Variables, "variables"),
            (ProjectSettingsPage::Delivery, "delivery"),
            (ProjectSettingsPage::Build, "build"),
            (ProjectSettingsPage::Telemetry, "telemetry"),
            (ProjectSettingsPage::Access, "access"),
        ] {
            assert_eq!(page.id(), expected_id);
            assert_eq!(
                page.url("https://studio.example/", project),
                format!("https://studio.example/#settings/projects/{project}/{expected_id}")
            );
            assert_eq!(
                project_settings(ORIGIN, project, page),
                format!("https://studio.example/#settings/projects/{project}/{expected_id}")
            );
        }
    }

    #[test]
    fn a_delivery_question_links_the_projects_source_settings_once() {
        let project = Uuid::nil();
        let origin = "https://example.com/";
        let url = crate::source::readiness::settings_url("https://example.com", project);
        let question =
            "Check that the repository still exists, in the project's Source settings. Then retry.";
        let linked = linkify_delivery_question(question, origin, project);
        assert_eq!(
            linked,
            format!(
                "Check that the repository still exists, in [the project's Source settings]({url}). Then retry."
            )
        );
        // Asking again stores the same text, so a retried question is not a changed one.
        assert_eq!(linkify_delivery_question(&linked, origin, project), linked);
        // Code stays code, and other settings paths still link as before.
        let code = "Run `the project's Source settings` here.";
        assert_eq!(linkify_delivery_question(code, origin, project), code);
        assert!(
            linkify_delivery_question("Settings → Instance → Inference", origin, project)
                .contains("](https://example.com/#settings/instance-inference)")
        );
        // Without a valid origin nothing is linked.
        assert_eq!(
            linkify_delivery_question(question, "not a url", project),
            question
        );
    }

    #[test]
    fn a_delivery_question_links_source_settings_in_its_own_words_and_never_nests() {
        let project = Uuid::nil();
        let origin = "https://example.com";
        let url = crate::source::readiness::settings_url(origin, project);
        // A model that rewrote the sandbox's sentence still gets the link.
        assert_eq!(
            linkify_delivery_question("Fix the branch in Source settings.", origin, project),
            format!("Fix the branch in [Source settings]({url}).")
        );
        // Code earlier in the text does not hide a later occurrence.
        assert_eq!(
            linkify_delivery_question(
                "Run `git push`, then open the project's Source settings.",
                origin,
                project
            ),
            format!("Run `git push`, then open [the project's Source settings]({url}).")
        );
        // Words inside another link's label stay that link: no link inside a link.
        let other = "See [why the project's Source settings matter](https://example.com/doc).";
        assert_eq!(linkify_delivery_question(other, origin, project), other);
        // "the project's" form links in any case.
        assert_eq!(
            linkify_delivery_question("Check the project's source settings.", origin, project),
            format!("Check [the project's source settings]({url}).")
        );
        // A bare "Source settings" after "in" or "open" is the project's page.
        assert_eq!(
            linkify_delivery_question("Open Source settings, then retry.", origin, project),
            format!("Open [Source settings]({url}), then retry.")
        );
        // Words that are not the project's page stay plain.
        for plain in [
            "Change the open source settings of the repository.",
            "Check your Personal Source settings.",
            "Personal source settings apply.",
            "Ask an admin to check the instance's Source settings.",
            "Check in your organization's Source settings.",
            "Check the Source settings of GitHub.",
        ] {
            assert_eq!(linkify_delivery_question(plain, origin, project), plain);
        }
        // An instance breadcrumb keeps its own page, as linkify_settings links it.
        for breadcrumb in [
            "Open Settings → Instance → Source settings to allow it.",
            "Open Settings → Instance → Source to allow it.",
        ] {
            let linked = linkify_delivery_question(breadcrumb, origin, project);
            assert_eq!(linked, linkify_settings(breadcrumb, origin), "{breadcrumb}");
            assert!(linked.contains("#settings/instance-source"), "{linked}");
            assert!(!linked.contains(&url), "{linked}");
        }
    }

    #[test]
    fn linkify_settings_hyperlinks_canonical_paths_and_respects_markdown() {
        let origin = "https://example.com/";
        // Core Inference + sub-tab longest-match-first cases
        assert_eq!(
            linkify_settings("Settings → Instance Inference → Models", origin),
            "[Settings → Instance Inference → Models](https://example.com/#settings/instance-inference?tab=models)"
        );
        assert_eq!(
            linkify_settings("Settings → Instance → Inference → Models", origin),
            "[Settings → Instance → Inference → Models](https://example.com/#settings/instance-inference?tab=models)"
        );
        assert_eq!(
            linkify_settings("Settings -> Instance Inference -> Connections", origin),
            "[Settings -> Instance Inference -> Connections](https://example.com/#settings/instance-inference?tab=connections)"
        );
        assert_eq!(
            linkify_settings("Settings → Instance → Inference", origin),
            "[Settings → Instance → Inference](https://example.com/#settings/instance-inference)"
        );
        assert_eq!(
            linkify_settings("Settings → Personal Inference → Models", origin),
            "[Settings → Personal Inference → Models](https://example.com/#settings/personal-inference?tab=models)"
        );
        assert_eq!(
            linkify_settings("Settings → Personal → Inference → Connections", origin),
            "[Settings → Personal → Inference → Connections](https://example.com/#settings/personal-inference?tab=connections)"
        );
        assert_eq!(
            linkify_settings("Settings → Personal → Inference", origin),
            "[Settings → Personal → Inference](https://example.com/#settings/personal-inference)"
        );

        // Separators, case-insensitivity, bold wrappers, and trailing punctuation
        assert_eq!(
            linkify_settings("Settings > Personal > Agents", origin),
            "[Settings > Personal > Agents](https://example.com/#settings/agents)"
        );
        assert_eq!(
            linkify_settings("Open **Settings → Instance → Web search** now.", origin),
            "Open **[Settings → Instance → Web search](https://example.com/#settings/web-search)** now."
        );
        assert_eq!(
            linkify_settings("(see Settings → Personal → Source).", origin),
            "(see [Settings → Personal → Source](https://example.com/#settings/personal-source))."
        );
        assert_eq!(
            linkify_settings("Go to settings -> organization -> business units!", origin),
            "Go to [settings -> organization -> business units](https://example.com/#settings/units)!"
        );
        assert_eq!(
            linkify_settings(
                "Check Settings → Agents and Settings → Instance → Build.",
                origin
            ),
            "Check [Settings → Agents](https://example.com/#settings/agents) and [Settings → Instance → Build](https://example.com/#settings/build-providers)."
        );

        // Agents → Webhook routes (longest-match-first, no dangling `→ Webhook`)
        assert_eq!(
            linkify_settings("Settings → Agents → Webhook", origin),
            "[Settings → Agents → Webhook](https://example.com/#settings/agents)"
        );
        assert_eq!(
            linkify_settings("Settings → Personal → Agents → Webhook", origin),
            "[Settings → Personal → Agents → Webhook](https://example.com/#settings/agents)"
        );
        assert_eq!(
            linkify_settings(
                "Save it under Settings > Agents > Webhook or Settings -> Personal -> Agents -> Webhook.",
                origin
            ),
            "Save it under [Settings > Agents > Webhook](https://example.com/#settings/agents) or [Settings -> Personal -> Agents -> Webhook](https://example.com/#settings/agents)."
        );

        // Untouched cases: already-linked, inline code, fenced code blocks, autolinks, project-scoped, empty origin
        for untouched in [
            "[Settings → Personal → Agents](https://other.example/#settings/agents)",
            "[Settings → Personal → Agents][agents-ref]",
            "`Settings → Personal → Agents`",
            "``Settings → Instance Inference → Models``",
            "```\nSettings → Personal → Agents\n```",
            "~~~\nSettings → Instance Inference → Models\n~~~",
            "<https://example.com/#settings/agents>",
            "Settings → Project → Source",
            "Settings → Project → Access",
        ] {
            assert_eq!(
                linkify_settings(untouched, origin),
                untouched,
                "untouched: {untouched}"
            );
        }
        assert_eq!(
            linkify_settings("Settings → Instance Inference → Models", ""),
            "Settings → Instance Inference → Models"
        );

        // Idempotent when called twice
        let once = linkify_settings(
            "In Settings → Instance Inference → Models a local endpoint is configured.",
            origin,
        );
        assert_eq!(linkify_settings(&once, origin), once);
    }
}
