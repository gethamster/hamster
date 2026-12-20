//! The evidence check on a change (decision e2523454, on the two-axis evidence rule).
//!
//! A change's files say what evidence it needs: a change to what people see on screen needs a
//! before and an after; a change that crosses a runtime boundary (routes, MCP, migrations,
//! proxy and container config, webhooks, background jobs) needs one item of real observed
//! output; anything else is covered by its description. A `Not checked here:` line in the
//! description is a stated reason the live check was blocked. The check is computed from what
//! the change holds now, so a raise and every read give the same answer, and an older change
//! shows its state too. It refuses a member's raise in one case only ([`refusal`]).
use crate::{
    AppState,
    error::{AppError, AppResult},
    media,
};
use serde_json::{Value, json};

/// File endings of what people see on screen.
const SCREEN_SUFFIXES: &[&str] = &[
    ".tsx", ".jsx", ".vue", ".svelte", ".css", ".scss", ".sass", ".less", ".html", ".astro",
];
/// Source file endings whose path can mark a runtime boundary.
const CODE_SUFFIXES: &[&str] = &[
    ".rs", ".go", ".py", ".ts", ".js", ".mjs", ".java", ".kt", ".rb", ".php", ".cs", ".ex",
];
/// Path parts of code that crosses a process or service edge.
const BOUNDARY_MARKERS: &[&str] = &[
    "route", "handler", "/api/", "mcp", "webhook", "nginx", "proxy", "/auth", "/jobs/", "worker",
    "grpc", "gateway", "endpoint", "slack",
];
/// Files that cross a runtime boundary by what they are: schemas, service and proxy
/// configuration, container images, infrastructure as code and service units.
const BOUNDARY_FILES: &[&str] = &[
    ".sql",
    ".proto",
    ".conf",
    "dockerfile",
    "containerfile",
    ".dockerfile",
    ".nginx",
    ".tf",
    ".tfvars",
    ".hcl",
    ".service",
    ".timer",
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];
/// Path parts of infrastructure and deployment code in any repository: what it renders or
/// applies changes how a live system is deployed, whatever language it is written in.
const INFRA_MARKERS: &[&str] = &[
    "/infra/",
    "/infrastructure/",
    "/deploy/",
    "/deploys/",
    "/deployment/",
    "/deployments/",
    "/k8s/",
    "/kubernetes/",
    "/helm/",
    "/charts/",
    "/manifests/",
    "/kustomize/",
    "/terraform/",
    "/tofu/",
    "/opentofu/",
    "/ansible/",
    "/systemd/",
    "/ops/",
];
/// File name parts of deployment code outside such folders (`deploy.sh`, `k8s.rs`,
/// `kubernetes_render.go`, `helmfile.yaml`, `rollout.py`).
const INFRA_NAMES: &[&str] = &[
    "deploy",
    "rollout",
    "kubernetes",
    "k8s",
    "helm",
    "terraform",
    "tofu",
    "kustomization",
];
/// Endings of prose, which needs no evidence wherever it lives.
const PROSE_SUFFIXES: &[&str] = &[".md", ".mdx", ".txt", ".rst", ".adoc"];
/// Path parts of tests, which need no evidence of their own.
const TEST_MARKERS: &[&str] = &[
    "/test/",
    "/tests/",
    "/__tests__/",
    "/spec/",
    "/fixtures/",
    "_test.",
    ".test.",
    ".spec.",
    "_tests.rs",
    "/tests.rs",
    "/test.rs",
    "/e2e/",
];
/// The description line that states why a live check could not run.
const STATED_REASON: &str = "not checked here:";
/// Defensive upper bound for a stated reason so pathological inputs cannot bloat responses
/// while normal multi-sentence reasons stay intact.
const MAX_STATED_REASON_CHARS: usize = 4_000;
/// How many example files the check names.
const NAMED: usize = 3;

fn is_test(path: &str) -> bool {
    let path = format!("/{path}");
    TEST_MARKERS.iter().any(|marker| path.contains(marker))
}

/// A file people see on screen.
pub(crate) fn is_screen(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !is_test(&lower) && SCREEN_SUFFIXES.iter().any(|end| lower.ends_with(end))
}

/// A file whose change crosses a runtime boundary.
pub(crate) fn is_boundary(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if is_test(&lower) || is_screen(&lower) {
        return false;
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if PROSE_SUFFIXES.iter().any(|end| name.ends_with(end)) {
        return false;
    }
    let rooted = format!("/{lower}");
    if INFRA_MARKERS.iter().any(|marker| rooted.contains(marker))
        || INFRA_NAMES.iter().any(|part| name.contains(part))
    {
        return true;
    }
    if BOUNDARY_FILES
        .iter()
        .any(|end| name.ends_with(end) || name == end.trim_start_matches('.'))
        || lower.contains("/migrations/")
    {
        return true;
    }
    CODE_SUFFIXES.iter().any(|end| lower.ends_with(end))
        && BOUNDARY_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// What a change's files ask for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    pub(crate) screens: Vec<String>,
    pub(crate) boundary: Vec<String>,
}

impl Needs {
    pub(crate) fn of<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut needs = Self::default();
        for path in paths {
            if is_screen(path) {
                needs.screens.push(path.to_owned());
            } else if is_boundary(path) {
                needs.boundary.push(path.to_owned());
            }
        }
        needs
    }

    /// The items the change needs: a before and an after for screens, one for a boundary.
    fn required(&self) -> usize {
        match (self.screens.is_empty(), self.boundary.is_empty()) {
            (false, _) => 2,
            (true, false) => 1,
            (true, true) => 0,
        }
    }
}

/// Truncate `text` to at most `max_chars` characters at a word boundary when possible,
/// appending `…` so callers never silently slice mid-word.
fn truncate_reason(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let limit = max_chars.saturating_sub(1);
    let prefix: String = text.chars().take(limit).collect();
    let trimmed = match prefix.rfind(char::is_whitespace) {
        Some(idx) if idx > 0 => prefix[..idx].trim_end(),
        _ => prefix.trim_end(),
    };
    format!("{trimmed}…")
}

/// The reason the description states for a live check that could not run, if it states one.
pub(crate) fn stated_reason(description: Option<&str>) -> Option<String> {
    let description = description?;
    let lower = description.to_ascii_lowercase();
    let at = lower.find(STATED_REASON)?;
    // ASCII lowercasing preserves byte offsets, and the marker is ASCII.
    let rest = description.get(at + STATED_REASON.len()..)?;
    let reason = rest.lines().next().unwrap_or_default().trim();
    let reason = match reason.is_empty() {
        true => rest.trim().lines().next().unwrap_or_default().trim(),
        false => reason,
    };
    (!reason.is_empty()).then(|| truncate_reason(reason, MAX_STATED_REASON_CHARS))
}

fn named(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(NAMED).map(String::as_str).collect();
    match paths.len() > NAMED {
        true => format!("{} and {} more", shown.join(", "), paths.len() - NAMED),
        false => shown.join(", "),
    }
}

/// How to add what is missing to `change` (a change id as `read changes` gives it).
fn how_to_add(needs: &Needs, change: &str) -> String {
    let what = match needs.screens.is_empty() {
        false => {
            "Take a screenshot of the screen before the change and one after, on the running app."
        }
        true => {
            "Run the changed path for real (the compiled binary or local stack) and capture what it did: a log line, an API or MCP response, or a terminal shot of the real behaviour."
        }
    };
    format!(
        "{what} Add each to the change: create media?key=<key>&type=<type>&size=<bytes>&sha256=<hex>&target=change:{change}&side=before (then side=after), or show an item already on the thread with create media/<mediaId>/attachments?key=<key>&target=change:{change}. A local session can also pass &media=<mediaId>,<mediaId> when it raises. If the live check could not run, add a line 'Not checked here: <why>' to the description and raise again."
    )
}

/// The evidence check of a change with `paths`, `items` of media and `description`.
pub(crate) fn assess(
    change: &str,
    paths: &[&str],
    items: usize,
    description: Option<&str>,
) -> Value {
    let needs = Needs::of(paths.iter().copied());
    let required = needs.required();
    let mut kinds = Vec::new();
    if !needs.screens.is_empty() {
        kinds.push("screens");
    }
    if !needs.boundary.is_empty() {
        kinds.push("runtime");
    }
    let reason = stated_reason(description);
    let (state, label) = match (required, items >= required, &reason) {
        (0, _, _) => ("notRequired", "No evidence needed"),
        (_, true, _) => ("attached", "Evidence attached"),
        (_, false, Some(_)) => ("blocked", "Evidence blocked"),
        (_, false, None) if items == 0 => ("missing", "No evidence"),
        (_, false, None) => ("missing", "Evidence incomplete"),
    };
    let mut check = json!({
        "state": state, "label": label, "needs": kinds,
        "required": required, "attached": items,
    });
    if !needs.screens.is_empty() {
        check["screens"] = json!(named(&needs.screens));
    }
    if !needs.boundary.is_empty() {
        check["runtime"] = json!(named(&needs.boundary));
    }
    if let Some(reason) = reason.filter(|_| state == "blocked") {
        check["reason"] = json!(reason);
    }
    if state == "missing" {
        let missing = match needs.screens.is_empty() {
            false => format!(
                "This change touches what people see ({}), so it needs a before and an after screenshot; it has {items}.",
                named(&needs.screens)
            ),
            true => format!(
                "This change crosses a runtime boundary ({}), so it needs real observed output from a live check; it has none.",
                named(&needs.boundary)
            ),
        };
        check["missing"] = json!(missing);
        check["howToAdd"] = json!(how_to_add(&needs, change));
    }
    check
}

/// The live media items on `change` (an id as `read changes` gives it). A change that takes
/// no media, or one that cannot be read just now, has none.
pub(crate) async fn items_on(state: &AppState, change: &str) -> usize {
    listed(state, change).await.unwrap_or(0)
}

/// [`items_on`], but `None` when the media could not be listed just now.
async fn listed(state: &AppState, change: &str) -> Option<usize> {
    let target = media::TargetRef::parse(&format!("change:{change}")).ok()?;
    match media::target_media(state, &target).await {
        Ok(items) => Some(items.len()),
        Err(error) => {
            tracing::warn!(%change, ?error, "The evidence check could not list the change's media");
            None
        }
    }
}

/// The evidence check of `change` as it is now: its files, its media and its description.
/// None for a change that takes no media (a live thread branch or a merged revision), and
/// when its media cannot be listed just now ([`checked`]).
pub(crate) async fn of_change(
    state: &AppState,
    change: &str,
    files: &[Value],
    description: Option<&str>,
) -> Option<Value> {
    media::TargetRef::parse(&format!("change:{change}")).ok()?;
    let paths: Vec<&str> = files
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    checked(change, &paths, listed(state, change).await, description)
}

/// The check for `items` of media, or none when they are unknown: a failed lookup is not
/// "no evidence", so it never shows as missing evidence.
fn checked(
    change: &str,
    paths: &[&str],
    items: Option<usize>,
    description: Option<&str>,
) -> Option<Value> {
    items.map(|items| assess(change, paths, items, description))
}

/// The one raise the check refuses: screens changed, the raise gives no media, the change
/// holds none (`items`), and the description states no reason. Every other gap is a warning.
pub(crate) fn refusal(
    paths: &[&str],
    given: usize,
    items: usize,
    description: Option<&str>,
) -> AppResult<()> {
    let needs = Needs::of(paths.iter().copied());
    if needs.screens.is_empty() || given > 0 || items > 0 || stated_reason(description).is_some() {
        return Ok(());
    }
    Err(AppError::ConflictWithRecovery {
        message: format!(
            "This change touches what people see ({}) and has no evidence, so it was not raised.",
            named(&needs.screens)
        ),
        recovery: "Take a before and an after screenshot of the running app, add both to the thread (create media?key=<key>&type=<type>&size=<bytes>&sha256=<hex>&target=thread:<threadId>&side=before, then side=after), and raise again with &media=<beforeId>,<afterId>. If a live check truly could not run, add a line 'Not checked here: <why>' to the description and raise again.".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Media that could not be listed gives no check, so a card shows no evidence line
    /// instead of "No evidence"; a known count of none is still missing evidence.
    #[test]
    fn unknown_media_gives_no_check() {
        let paths = ["src/routes/hello.rs"];
        assert_eq!(checked("submission:s", &paths, None, None), None);
        let none = checked("submission:s", &paths, Some(0), None).unwrap();
        assert_eq!(
            (&none["state"], &none["label"]),
            (&json!("missing"), &json!("No evidence"))
        );
    }

    #[test]
    fn files_are_classified_by_what_they_change() {
        assert!(is_screen("apps/studio/web/src/EvidenceSection.tsx"));
        assert!(is_screen("web/styles/app.css"));
        assert!(!is_screen("apps/studio/web/src/EvidenceSection.test.tsx"));
        assert!(is_boundary("apps/studio/server/src/system_mcp/server.rs"));
        assert!(is_boundary("apps/studio/server/migrations/0101_x.sql"));
        assert!(is_boundary("deploy/Dockerfile"));
        assert!(!is_boundary(
            "apps/studio/server/src/source/change_title.rs"
        ));
        assert!(!is_boundary("apps/studio/server/tests/mcp_raise.rs"));
        // A module's own test file (`mod tests;`), as in hosted_feedback/tests.rs.
        assert!(!is_boundary(
            "apps/studio/server/src/system_mcp/hosted_feedback/tests.rs"
        ));
        assert!(!is_boundary("README.md"));
    }

    /// Platform change 4cc62948 (oss-dashboard, tenant-manager) changed how tenant
    /// identity rolls out on Kubernetes and read "No evidence needed".
    #[test]
    fn infrastructure_and_deployment_code_crosses_a_runtime_boundary() {
        for path in [
            "cmd/tenant-manager/src/infra/runtime/tenant_identity.rs",
            "cmd/tenant-manager/src/infra/runtime/tracks/surge.rs",
            "deploy/k8s/studio.yaml",
            "charts/studio/values.yaml",
            "infra/tenant/main.tf",
            "modules/network/variables.tf",
            "terragrunt.hcl",
            "images/agent/Containerfile",
            "studio.dockerfile",
            "docker-compose.yml",
            "units/system-updater.service",
            "scripts/deploy.sh",
            "src/kubernetes_render.go",
            "ops/runbook-check.py",
        ] {
            assert!(is_boundary(path), "{path}");
        }
        for path in [
            "cmd/tenant-manager/src/infra/runtime/tracks/surge_tests.rs",
            "deploy/README.md",
            "docs/kubernetes.md",
            "apps/studio/server/src/source/change_title.rs",
        ] {
            assert!(!is_boundary(path), "{path}");
        }
        let files = [
            "README.md",
            "cmd/tenant-manager/src/infra/runtime/tenant_identity.rs",
            "cmd/tenant-manager/src/infra/runtime/tracks/existing.rs",
            "cmd/tenant-manager/src/infra/runtime/tracks/surge.rs",
            "cmd/tenant-manager/src/infra/runtime/tracks/surge_tests.rs",
        ];
        let check = assess("submission:4cc62948", &files, 0, None);
        assert_eq!(check["state"], "missing");
        assert_eq!(check["needs"], json!(["runtime"]));
    }

    #[test]
    fn a_screen_change_needs_a_before_and_an_after() {
        let paths = ["apps/web/src/Page.tsx", "apps/server/src/routes.rs"];
        let none = assess("submission:x", &paths, 0, None);
        assert_eq!(none["state"], "missing");
        assert_eq!(none["label"], "No evidence");
        assert_eq!(none["needs"], json!(["screens", "runtime"]));
        assert!(
            none["howToAdd"]
                .as_str()
                .unwrap()
                .contains("target=change:submission:x")
        );
        let one = assess("submission:x", &paths, 1, None);
        assert_eq!(one["label"], "Evidence incomplete");
        assert_eq!(assess("submission:x", &paths, 2, None)["state"], "attached");
    }

    #[test]
    fn a_runtime_change_needs_one_item_and_pure_logic_needs_none() {
        let runtime = ["apps/server/src/system_mcp/tools.rs"];
        assert_eq!(assess("c", &runtime, 0, None)["state"], "missing");
        assert_eq!(assess("c", &runtime, 1, None)["state"], "attached");
        let logic = ["apps/server/src/source/change_title.rs", "docs/x.md"];
        assert_eq!(assess("c", &logic, 0, None)["state"], "notRequired");
    }

    #[test]
    fn a_stated_reason_shows_as_blocked_with_the_reason() {
        let paths = ["apps/web/src/Page.tsx"];
        let text = "Fixes the badge.\n\nNot checked here: the stack needs a Slack workspace.";
        let check = assess("c", &paths, 0, Some(text));
        assert_eq!(check["state"], "blocked");
        assert_eq!(check["reason"], "the stack needs a Slack workspace.");
        assert!(check.get("missing").is_none());
    }

    #[test]
    fn long_multi_sentence_stated_reason_is_preserved_in_full() {
        let paths = ["apps/web/src/Page.tsx"];
        let reason = "Screenshots of passing and failing verdict checks on a real change were not produced because there is no live Studio stack; run Studio with the verdict service and real change verdicts to capture them. The controller-to-Studio journey was not run end to end because the judging runner is separate and there is no live Studio stack; configure the service and read credential, pass OSS_VERDICT_CHANGE, and exercise a delivery. Postgres change lookup and Studio approval and merge were not run because there is no Postgres stack; run the ignored service tests and Studio approval-and-merge database test against a database. Two CLI process-stop tests failed in this sandbox on both this branch and unchanged base; investigate and rerun those tests on another host.";
        assert!(reason.chars().count() > 300);
        let text = format!("Summary.\n\nNot checked here: {reason}");
        let check = assess("c", &paths, 0, Some(&text));
        assert_eq!(check["state"], "blocked");
        assert_eq!(check["reason"], reason);
    }

    #[test]
    fn pathologically_long_stated_reason_truncates_cleanly_at_word_boundary() {
        let sentence = "The external staging environment is unreachable from this sandbox. ";
        let long_reason = sentence.repeat(80);
        assert!(long_reason.chars().count() > MAX_STATED_REASON_CHARS);
        let text = format!("Summary.\n\nNot checked here: {long_reason}");
        let extracted = stated_reason(Some(&text)).expect("reason extracted");
        assert!(extracted.chars().count() <= MAX_STATED_REASON_CHARS);
        assert!(extracted.ends_with('…'));
        assert!(!extracted.ends_with(" …"));
        // Truncated at a word boundary, not mid-word.
        let without_ellipsis = extracted.strip_suffix('…').unwrap();
        assert!(
            long_reason
                .trim()
                .get(without_ellipsis.len()..)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace)),
            "expected truncation at word boundary, got tail: {:?}",
            &without_ellipsis[without_ellipsis.len().saturating_sub(30)..]
        );
    }

    #[test]
    fn non_ascii_before_stated_reason_preserves_extraction() {
        let text = "İstanbul — updated notice.\n\nNot checked here: requires live Slack bot token.";
        assert_eq!(
            stated_reason(Some(text)).as_deref(),
            Some("requires live Slack bot token.")
        );
    }

    #[test]
    fn only_a_bare_screen_change_is_refused() {
        let screens = ["apps/web/src/Page.tsx"];
        assert!(refusal(&screens, 0, 0, None).is_err());
        assert!(refusal(&screens, 2, 0, None).is_ok());
        assert!(refusal(&screens, 0, 1, None).is_ok());
        assert!(refusal(&screens, 0, 0, Some("Not checked here: no browser.")).is_ok());
        assert!(refusal(&["apps/server/src/routes.rs"], 0, 0, None).is_ok());
    }
}
