//! A scope drafted from a member's own delegation request (ADR 0007). Chief may
//! delegate a small, clear request without first authoring a scope: System
//! publishes the request as a proposed `scopes/` document and, when the
//! delegating member holds `approve` on the project, records that member's
//! acceptance of it, marked as automatic. Delivery then binds the accepted scope
//! at an exact revision exactly as for an authored scope. Without `approve` the
//! scope stays proposed for an authorized person to decide in Studio.
use super::acceptance::{self, Channel, Decide, member_may};
use super::okf::{self, Status};
use super::*;
use serde_yaml::{Mapping, Value as Yaml};

/// Recorded as the acceptance rationale, so the receipt and the file's
/// `supabuild.decision_note` distinguish it from a reviewed acceptance.
pub(crate) const AUTOMATIC: &str = "acceptance: automatic-from-request";
/// Recorded when the author of a proposed scope delegates it from chat.
pub(crate) const DELEGATED_BY_AUTHOR: &str = "acceptance: delegated-by-author";
const ORIGIN: &str = "delegation-request";
const SLUG: usize = 48;

/// Stable identity of one delegation's drafted scope: a replay of the same
/// delegation operation reuses the same file and publication receipts.
struct Identity {
    file: Uuid,
    tag: String,
}

impl Identity {
    fn of(key: &str) -> Self {
        let digest = Sha256::digest(key.as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        Self {
            file: uuid::Builder::from_random_bytes(bytes).into_uuid(),
            tag: format!("{digest:x}")[..32].to_owned(),
        }
    }
}

fn slug(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= SLUG {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "request".into()
    } else {
        slug.into()
    }
}

fn draft(title: &str, message: &str) -> AppResult<String> {
    let mut extension = Mapping::new();
    extension.insert("status".into(), Status::Proposed.as_str().into());
    extension.insert("origin".into(), ORIGIN.into());
    let mut meta = Mapping::new();
    meta.insert("type".into(), "scope".into());
    meta.insert("title".into(), title.trim().into());
    meta.insert(okf::EXTENSION.into(), Yaml::Mapping(extension));
    okf::compose(
        &meta,
        &format!("# {}\n\n{}\n", title.trim(), message.trim()),
    )
    .map_err(invalid)
}

/// The request's published scope: its file, path, revision and whether it is accepted.
pub(crate) struct Published {
    pub(crate) file: Uuid,
    pub(crate) path: String,
    pub(crate) revision: Uuid,
    pub(crate) accepted: bool,
    tag: String,
}

/// Publishes the request's scope as the member's proposal (a replay reuses it) and says
/// whether it is accepted. Refuses with a conflict when it was rejected or retired.
/// `key` identifies the request: a delegation's conversation and operation ID, or a
/// Signals incident's start operation.
pub(crate) async fn publish(
    state: &AppState,
    grant: &Grant,
    key: &str,
    title: &str,
    message: &str,
) -> AppResult<Published> {
    let identity = Identity::of(key);
    let path = format!(
        "scopes/{}-{}.md",
        slug(title),
        &identity.file.simple().to_string()[..8]
    );
    // The draft is the member's own publication, admitted under their grant.
    authorize(state, &Authority::from(grant), "edit").await?;
    let storage = Storage::configured()?;
    let mut tx = state.pool.begin().await?;
    apply_system_tx(
        state,
        &mut tx,
        grant.project_id,
        grant.actor_id,
        &format!("request-scope:{}", identity.tag),
        None,
        vec![(identity.file, path.clone(), draft(title, message)?)],
        &storage,
    )
    .await?;
    tx.commit().await?;
    let snapshot = load_unchecked(state, grant.project_id, None, &storage).await?;
    let status = snapshot
        .files
        .iter()
        .find(|f| f.0 == identity.file)
        .and_then(|f| okf::parse(&f.2).ok())
        .and_then(|c| c.status);
    match status {
        Some(Status::Accepted | Status::Proposed) => Ok(Published {
            file: identity.file,
            path,
            revision: snapshot.revision,
            accepted: status == Some(Status::Accepted),
            tag: identity.tag,
        }),
        other => Err(AppError::Conflict(format!(
            "The scope drafted for this request ({path}, file {}) is {}; start new work with another operationId or an accepted scopeId.",
            identity.file,
            other.map_or("missing", Status::as_str)
        ))),
    }
}

/// The status of scope `file` in `project` now; `None` when it is gone.
pub(crate) async fn status(
    state: &AppState,
    project: Uuid,
    file: Uuid,
) -> AppResult<Option<Status>> {
    let snapshot = load_unchecked(state, project, None, &Storage::configured()?).await?;
    Ok(snapshot
        .files
        .iter()
        .find(|f| f.0 == file)
        .and_then(|f| okf::parse(&f.2).ok())
        .and_then(|c| c.status))
}

/// Publishes the request's scope and returns its file ID once accepted.
/// Refuses with a conflict naming the proposal when it awaits acceptance.
/// The acceptance is recorded under `channel`: `Studio` when a member asked Chief, `System`
/// when a Signals incident starts work with nobody present.
pub(crate) async fn accepted(
    state: &AppState,
    grant: &Grant,
    key: &str,
    title: &str,
    message: &str,
    channel: Channel,
) -> AppResult<Uuid> {
    let Published {
        file,
        path,
        revision,
        accepted,
        tag,
    } = publish(state, grant, key, title, message).await?;
    if accepted {
        return Ok(file);
    }
    let Some(member) = member_may(state, grant, "approve").await? else {
        return Err(AppError::Conflict(format!(
            "Drafted scope {path} (file {file}) from this request; it awaits acceptance by someone with approve on this project in Studio. No thread was started. Once it is accepted, delegate again with scopeId {file}."
        )));
    };
    acceptance::decide_approved(
        &member,
        grant,
        &format!("request-scope-accept:{tag}"),
        Decide {
            file_id: file,
            revision,
            action: "accept".into(),
            rationale: AUTOMATIC.into(),
        },
        channel,
    )
    .await?;
    Ok(file)
}

/// Reject incomplete handoffs before using the member's approval. Verdict itself
/// validates the full contract and hashes any referenced files in the checkout. The refusal
/// says what is wrong and carries the block to send, started for the work named `title`.
pub(crate) fn contract_project(document: &str, title: &str) -> AppResult<String> {
    match contract_summary(document) {
        Ok((name, _)) => Ok(name),
        Err(problem) => Err(AppError::InvalidCode {
            code: "verdict_contract_incomplete",
            message: format!(
                "No thread was started: code delivery in this project needs one complete ```toml oss-verdict-contract block, and {problem}. Send the request again with this block below it in message, not indented. Replace every {OPEN}…{CLOSE} and keep the quotes around it:\n\n{}\n\nThe command must fail when the outcome is wrong. With a scopeId, the block belongs in that scope instead. For work that changes no code, set readOnly true instead",
                contract_template(title)
            ),
        }),
    }
}

/// Marks what the author still has to write in [`contract_template`].
const OPEN: &str = "<<";
const CLOSE: &str = ">>";

/// The values stand in literal quotes, because a command or a sentence often holds quotes itself.
fn contract_template(title: &str) -> String {
    format!(
        r#"```toml oss-verdict-contract
author = "Chief"
project = "{OPEN}repository to change, or this project's name if you are not sure{CLOSE}"
thread = "{}"
version = 1
[[check]]
id = "outcome"
run = '''{OPEN}one safe shell command in the checkout that prints PASS only when the outcome holds{CLOSE}'''
expect = "PASS"
timeout_secs = 60
[[obligation]]
id = "outcome-holds"
claim = '''{OPEN}what must be true afterwards{CLOSE}'''
falsifier = '''{OPEN}the wrong result that makes the command fail{CLOSE}'''
check = "outcome"
```"#,
        slug(title)
    )
}

/// Keep the displayable obligations beside the pin so an unrun contract
/// doesn't need to be read from the latest, potentially different revision. An error says
/// what is missing, to follow "and".
pub(super) fn contract_summary(document: &str) -> Result<(String, Vec<serde_json::Value>), String> {
    let mut lines = document.lines();
    let mut project = None;
    while let Some(line) = lines.next() {
        if !line.starts_with("```") {
            continue;
        }
        if line != "```toml oss-verdict-contract" {
            lines.by_ref().find(|line| *line == "```");
            continue;
        }
        if project.is_some() {
            return Err("there is more than one".into());
        }
        let mut block = String::new();
        loop {
            let line = lines
                .next()
                .ok_or("the block is not closed with a line of three backticks")?;
            if line == "```" {
                break;
            }
            block.push_str(line);
            block.push('\n');
        }
        let contract: toml::Table = toml::from_str(&block)
            .map_err(|error| format!("the block is not valid TOML ({})", error.message()))?;
        let text = |entry: Option<&toml::Value>, name: &str| -> Result<String, String> {
            let value = entry
                .and_then(toml::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("{name} is missing or is not text"))?;
            // Accepting the template as it was sent would start work with no real check.
            if value.starts_with(OPEN) && value.ends_with(CLOSE) {
                return Err(format!("{name} still holds the template's own words"));
            }
            Ok(value.to_owned())
        };
        let name = text(contract.get("project"), "project")?;
        for (key, fields) in [
            ("check", &["id", "run"][..]),
            ("obligation", &["id", "claim", "falsifier", "check"][..]),
        ] {
            let entries = contract
                .get(key)
                .and_then(toml::Value::as_array)
                .filter(|entries| !entries.is_empty())
                .ok_or_else(|| format!("the block has no [[{key}]]"))?;
            for entry in entries {
                for field in fields {
                    text(entry.get(*field), &format!("a [[{key}]]'s {field}"))?;
                }
            }
        }
        let obligations=contract["obligation"].as_array().into_iter().flatten().map(|row| {
            let field=|key:&str|row.get(key).and_then(toml::Value::as_str);
            serde_json::json!({"id":field("id"),"claim":field("claim"),"falsifier":field("falsifier"),"decisionRef":field("decision_ref")})
        }).collect();
        project = Some((name, obligations));
    }
    project.ok_or_else(|| {
        if document.contains("oss-verdict-contract") {
            "its opening line is not exactly ```toml oss-verdict-contract, or stands inside another block"
        } else {
            "there is none"
        }
        .into()
    })
}

/// A member asking in chat to deliver a scope they wrote decides it there, as when
/// the scope is drafted from their request: the proposal at the knowledge head is
/// accepted with their approve authority. A scope whose current content someone
/// else wrote still needs that review in Studio, so it is left for `bind` to refuse.
pub(crate) async fn accept_authored(
    state: &AppState,
    grant: &Grant,
    scope: Uuid,
    key: &str,
    require_contract: bool,
) -> AppResult<()> {
    let storage = Storage::configured()?;
    let snapshot = load_unchecked(state, grant.project_id, None, &storage).await?;
    let file = snapshot.files.iter().find(|f| f.0 == scope);
    if require_contract {
        let content = &file.ok_or(AppError::NotFound)?.2;
        let title = okf::parse(content).map(|concept| concept.title);
        contract_project(content, title.as_deref().unwrap_or_default())?;
    }
    let status = file
        .and_then(|f| okf::parse(&f.2).ok())
        .filter(|concept| okf::is_scope(&concept.kind))
        .and_then(|concept| concept.status);
    if status != Some(Status::Proposed) {
        return Ok(());
    }
    let history = super::studio::history(state, grant.project_id, scope, &storage).await?;
    let author = history
        .get(0)
        .and_then(|entry| entry["actorId"].as_str())
        .and_then(|id| id.parse::<Uuid>().ok());
    if author != Some(grant.actor_id) {
        return Ok(());
    }
    let Some(member) = member_may(state, grant, "approve").await? else {
        return Ok(());
    };
    let tag = format!("{:x}", Sha256::digest(key.as_bytes()));
    acceptance::decide_approved(
        &member,
        grant,
        &format!("authored-scope-accept:{}", &tag[..32]),
        Decide {
            file_id: scope,
            revision: snapshot.revision,
            action: "accept".into(),
            rationale: DELEGATED_BY_AUTHOR.into(),
        },
        Channel::Studio,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    /// An author's own scope is accepted by delegating it whatever case its type uses:
    /// Chief writes `type: Scope`, and a case-sensitive check left it unaccepted.
    #[test]
    fn a_scope_is_recognised_in_any_case() {
        for kind in ["scope", "Scope", "SCOPE"] {
            assert!(okf::is_scope(kind), "{kind}");
        }
        assert!(!okf::is_scope("scopes"));
        let concept = okf::parse(
            "---\nid: 94f3c8e2-5104-4d8a-8b1e-3c9f2a1d6e54\ntype: Scope\ntitle: T\nsupabuild:\n  status: proposed\n---\nBody.\n",
        )
        .unwrap();
        assert!(okf::is_scope(&concept.kind));
        assert_eq!(concept.status, Some(Status::Proposed));
    }

    #[test]
    fn delegation_requires_one_contract_in_the_scope_itself() {
        let block = r#"```toml oss-verdict-contract
project = "shop"
thread = "totals"
version = 1
[[check]]
id = "total"
run = "./cart 12 8"
expect = "20"
[[obligation]]
id = "sums"
claim = "adds two prices"
falsifier = "wrong total"
check = "total"
```"#;
        let drafted = draft("Totals", &format!("Add prices.\n\n{block}")).unwrap();
        assert_eq!(contract_project(&drafted, "Totals").unwrap(), "shop");
        let rows = contract_summary(&drafted).unwrap().1;
        assert_eq!(rows[0]["claim"], "adds two prices");
        assert!(rows[0].get("run").is_none());
        for invalid in [
            String::new(),
            format!("{block}\n{block}"),
            block.trim_end_matches('`').into(),
            block.replace("[[obligation]]", "[[other]]"),
            block.replace("run =", "other ="),
            format!("{block}\n```toml oss-verdict-contract"),
            format!("```text\n{block}\n```"),
        ] {
            assert!(contract_project(&invalid, "Totals").is_err(), "{invalid}");
        }
    }

    /// One turn was refused 38 times with a sentence that named the block and not its shape.
    #[test]
    fn a_refused_contract_says_what_is_wrong_and_carries_the_block_to_fill_in() {
        let refusal = |message: &str| match contract_project(message, "Fix the cart total") {
            Err(AppError::InvalidCode { code, message }) => {
                assert_eq!(code, "verdict_contract_incomplete");
                message
            }
            other => panic!("{other:?}"),
        };
        let missing = refusal("Fix the cart total.");
        assert!(missing.contains("there is none"), "{missing}");
        assert!(missing.contains("No thread was started"), "{missing}");
        assert!(
            missing.contains("thread = \"fix-the-cart-total\""),
            "{missing}"
        );

        // The template sent back as it is starts nothing; filled in, it is complete.
        let template = contract_template("Fix the cart total");
        let copied = refusal(&format!("Fix the cart total.\n\n{template}"));
        assert!(
            copied.contains("project still holds the template's own words"),
            "{copied}"
        );
        let filled = template
            .replace(
                "<<repository to change, or this project's name if you are not sure>>",
                "shop",
            )
            .replace(OPEN, "")
            .replace(CLOSE, "");
        assert_eq!(contract_project(&filled, "Fix").unwrap(), "shop");
        // A command with quotes and backslashes fits as it is.
        let quoted = filled.replace(
            "one safe shell command in the checkout that prints PASS only when the outcome holds",
            r#"[ "$(./cart total 1 2)" = '3' ] && printf "PASS\n""#,
        );
        assert_ne!(quoted, filled);
        assert_eq!(contract_project(&quoted, "Fix").unwrap(), "shop");
        // Chief reads it whole and copies it, so it stays short.
        assert!(missing.len() < 1_000, "{}", missing.len());

        for (wrong, said) in [
            (filled.replace("[[check]]", "[[test]]"), "has no [[check]]"),
            (
                filled.replace("falsifier =", "wrong ="),
                "[[obligation]]'s falsifier",
            ),
            (filled.replace("version = 1", "version ="), "not valid TOML"),
            (format!("{filled}\n{filled}"), "more than one"),
            (filled.trim_end_matches('`').to_owned(), "not closed"),
            (filled.replacen("contract", "contract ", 1), "opening line"),
            (format!("> {filled}"), "opening line"),
        ] {
            let refused = refusal(&wrong);
            assert!(refused.contains(said), "{said}: {refused}");
        }
    }

    #[test]
    fn drafted_scope_is_a_minimal_proposed_scope() {
        let content = draft("Add a README section: \"usage\"", "Describe the project.").unwrap();
        let concept = okf::parse(&content).unwrap();
        assert_eq!(concept.kind, "scope");
        assert_eq!(concept.title, "Add a README section: \"usage\"");
        assert_eq!(concept.status, Some(Status::Proposed));
        assert!(concept.links.is_empty());
        assert_eq!(
            slug("Add a README section: \"usage\""),
            "add-a-readme-section-usage"
        );
        assert_eq!(slug("!!!"), "request");
        assert_eq!(Identity::of("a:b").file, Identity::of("a:b").file);
        assert_ne!(Identity::of("a:b").file, Identity::of("a:c").file);
    }
}
