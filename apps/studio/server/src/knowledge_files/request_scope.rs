//! A scope drafted from a member's own delegation request (ADR 0007). Chief may
//! delegate a small, clear request without first authoring a scope: System
//! publishes the request as a proposed `scopes/` document and, when the
//! delegating member holds `approve` on the project, records that member's
//! acceptance of it, marked as automatic. Delivery then binds the accepted scope
//! at an exact revision exactly as for an authored scope. Without `approve` the
//! scope stays proposed for an authorized person to decide in Studio.
use super::acceptance::{self, Decide};
use super::okf::{self, Status};
use super::*;
use serde_yaml::{Mapping, Value as Yaml};
use std::sync::Arc;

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

/// Publishes the request's scope and returns its file ID once accepted.
/// Refuses with a conflict naming the proposal when it awaits acceptance.
/// `key` identifies the delegation (its conversation and operation ID).
pub(crate) async fn accepted(
    state: &AppState,
    grant: &Grant,
    unattended: bool,
    key: &str,
    title: &str,
    message: &str,
) -> AppResult<Uuid> {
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
        Some(Status::Accepted) => return Ok(identity.file),
        Some(Status::Proposed) => {}
        other => {
            return Err(AppError::Conflict(format!(
                "The scope drafted for this request ({path}, file {}) is {}; start new work with another operationId or an accepted scopeId.",
                identity.file,
                other.map_or("missing", Status::as_str)
            )));
        }
    }
    let Some(member) = member_approval(state, grant, unattended).await? else {
        return Err(AppError::Conflict(format!(
            "Drafted scope {path} (file {}) from this request; it awaits acceptance by someone with approve on this project in Studio. No thread was started. Once it is accepted, delegate again with scopeId {}.",
            identity.file, identity.file
        )));
    };
    let mut tx = state.pool.begin().await?;
    acceptance::decide_tx(
        &member,
        &mut tx,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        None,
        &format!("request-scope-accept:{}", identity.tag),
        Decide {
            file_id: identity.file,
            revision: snapshot.revision,
            action: "accept".into(),
            rationale: AUTOMATIC.into(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(identity.file)
}

/// Acceptance is the delegating member's own human authority, never the grant's:
/// decide on their unscoped policy, and only when they hold approve and are present.
async fn member_approval(
    state: &AppState,
    grant: &Grant,
    unattended: bool,
) -> AppResult<Option<AppState>> {
    let member = AppState {
        authz: Arc::new(crate::authz::Authorization::new(state.pool.clone()).await?),
        ..state.clone()
    };
    match member
        .authz
        .check(grant.actor_id, grant.org_id, grant.project_id, "approve")
        .await
    {
        Ok(()) if !unattended => Ok(Some(member)),
        Ok(()) | Err(AppError::Forbidden | AppError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A member asking in chat to deliver a scope they wrote decides it there, as when
/// the scope is drafted from their request: the proposal at the knowledge head is
/// accepted with their approve authority. A scope whose current content someone
/// else wrote still needs that review in Studio, so it is left for `bind` to refuse.
pub(crate) async fn accept_authored(
    state: &AppState,
    grant: &Grant,
    unattended: bool,
    scope: Uuid,
    key: &str,
) -> AppResult<()> {
    let storage = Storage::configured()?;
    let snapshot = load_unchecked(state, grant.project_id, None, &storage).await?;
    let status = snapshot
        .files
        .iter()
        .find(|f| f.0 == scope)
        .and_then(|f| okf::parse(&f.2).ok())
        .filter(|concept| okf::is_scope(&concept.kind))
        .and_then(|concept| concept.status);
    if status != Some(Status::Proposed) {
        return Ok(());
    }
    let history = super::studio::history(state, grant.project_id, scope).await?;
    let author = history
        .get(0)
        .and_then(|entry| entry["actorId"].as_str())
        .and_then(|id| id.parse::<Uuid>().ok());
    if author != Some(grant.actor_id) {
        return Ok(());
    }
    let Some(member) = member_approval(state, grant, unattended).await? else {
        return Ok(());
    };
    let tag = format!("{:x}", Sha256::digest(key.as_bytes()));
    let mut tx = state.pool.begin().await?;
    acceptance::decide_tx(
        &member,
        &mut tx,
        grant.actor_id,
        grant.org_id,
        grant.project_id,
        None,
        &format!("authored-scope-accept:{}", &tag[..32]),
        Decide {
            file_id: scope,
            revision: snapshot.revision,
            action: "accept".into(),
            rationale: DELEGATED_BY_AUTHOR.into(),
        },
    )
    .await?;
    tx.commit().await?;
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
