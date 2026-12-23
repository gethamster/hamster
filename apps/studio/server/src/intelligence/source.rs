//! Chief's view of a project's Source: the same reads and saves as System MCP's `read source`,
//! `read source/repositories` and `update source/repositories` ([`shared::for_member`]), with
//! the member's own permissions. Hamster's web app draws a GitHub card under Chief's reply
//! that does each setup step in the chat, so a result keeps only facts and Chief's own next
//! step: no Settings links, connect links or MCP paths.
use super::{ExecutionContext, knowledge as store};
use crate::{
    AppState,
    error::{AppError, AppResult},
    system_mcp::source::{self as shared, Member},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    repositories: Option<Vec<String>>,
    /// `source.repositories.new`: the repository name the person gave, and the account for it.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    owner: Option<String>,
}

pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    match capability {
        "source.changes.list" => return list_changes(state, ctx, args).await,
        "source.changes.get" => return get_change(state, ctx, args).await,
        "source.changes.comment" => return comment_change(state, ctx, args).await,
        _ => {}
    }
    let input: Input = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid("Give the project and, to save, the repositories as owner/name.".into())
    })?;
    let member = member(state, ctx, input.project_id).await?;
    let read = |operation| shared::for_member(state, member, operation, &Value::Null);
    let source = match capability {
        "source.readiness" => read(shared::READINESS_OPERATION).await?,
        "source.repositories.list" => {
            private(state, ctx).await?;
            read(shared::LIST_OPERATION).await?
        }
        "source.repositories.select" => {
            private(state, ctx).await?;
            let picks = input.repositories.unwrap_or_default();
            if read(shared::READINESS_OPERATION).await?["provider"] == "our_git" {
                return Err(AppError::Conflict(format!(
                    "This project keeps its code in {PRODUCT_NAME} Built-in Git, so it has no GitHub repositories to choose."
                )));
            }
            let body = json!({"body": picks.join("\n")});
            shared::for_member(state, member, shared::SELECT_OPERATION, &body)
                .await
                .map_err(reach)?
        }
        "source.repositories.new" => {
            private(state, ctx).await?;
            let name = new_name(input.name.as_deref())?;
            let mut source = read(shared::READINESS_OPERATION).await?;
            // As listing and choosing: only a member who manages the project's repositories.
            if source["canConfigure"] != true {
                return Err(AppError::Forbidden);
            }
            // Only a GitHub project with a usable app has accounts to list. Otherwise, or while
            // GitHub cannot be reached, readiness says what to do, Built-in Git included.
            let listable = source["provider"] == "github"
                && source["appConfigured"] == true
                && source["githubUnavailable"] != true;
            if listable {
                match read(shared::LIST_OPERATION).await {
                    Ok(Value::Object(listed)) => {
                        for (key, value) in listed {
                            source[key] = value;
                        }
                    }
                    Ok(_) | Err(AppError::Unavailable(_)) => {}
                    Err(error) => return Err(reach(error)),
                }
            }
            return Ok(new_repository(
                &source,
                member.project_id,
                name,
                input.owner.as_deref(),
            ));
        }
        _ => return Err(AppError::Invalid("Unknown source capability.".into())),
    };
    let mut result = for_chief(&source);
    // The web app's inline card slot draws the Source card for this project.
    result["projectId"] = json!(member.project_id);
    let card_kind = if source["provider"] == "our_git" {
        "source"
    } else {
        "github"
    };
    let mut card = json!({"kind": card_kind, "projectId": member.project_id});
    if capability == "source.repositories.list" {
        card["openPicker"] = json!(true);
    }
    if source["provider"] != "our_git"
        && source["sourceReady"] != true
        && source["ourGitCreationAvailable"] == true
    {
        card["ourGitCreationAvailable"] = json!(true);
    }
    result["card"] = card;
    Ok(result)
}

/// A name GitHub accepts as written, so it goes into GitHub's page address unchanged.
fn new_name(name: Option<&str>) -> AppResult<Option<&str>> {
    let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    let valid = name.len() <= 100
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if !valid {
        return Err(AppError::Invalid(
            "A GitHub repository name has up to 100 letters, digits, '.', '-' or '_'.".into(),
        ));
    }
    Ok(Some(name))
}

/// GitHub's generic new-repository page when no GitHub account is connected yet (or on Built-in
/// Git), prefilled with the requested repository name (and owner, when given as a valid login).
fn fallback_new_repository_url(name: Option<&str>, owner: Option<&str>) -> String {
    let mut url = format!("{}/new?visibility=private", crate::github::app::DEFAULT_WEB);
    if let Some(owner) = owner.map(str::trim).filter(|o| {
        !o.is_empty() && o.len() <= 39 && o.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        url.push_str("&owner=");
        url.push_str(owner);
    }
    if let Some(name) = name {
        url.push_str("&name=");
        url.push_str(name);
    }
    url
}

/// GitHub's new-repository page for each connected account, with the name the person gave
/// filled in. No GitHub App permission lets this installation create a repository for the
/// person: they create it on GitHub, and the card shows it ready to choose.
fn new_repository(source: &Value, project: Uuid, name: Option<&str>, owner: Option<&str>) -> Value {
    let mut result = for_chief(source);
    let our_git_creation = source["ourGitCreationAvailable"] == true;
    let filled = name.map_or(String::new(), |name| format!(" with {name} filled in"));
    if source["provider"] == "our_git" {
        let create_url = fallback_new_repository_url(name, owner);
        result["createUrl"] = json!(create_url);
        result["nextStep"] = if source["sourceReady"] == false {
            json!(format!(
                "This project keeps its code in {PRODUCT_NAME} Built-in Git, and its repository is currently unavailable. Ask an organization admin to check its status. The card shown with your reply only shows Built-in Git status (no GitHub card or actions). {PRODUCT_NAME} does not create GitHub repositories itself; share createUrl so the person can open GitHub's new-repository page{filled} directly, then switch the project's source to GitHub in Source settings (connecting GitHub first if needed)."
            ))
        } else {
            json!(format!(
                "This project keeps its code in {PRODUCT_NAME} Built-in Git, not GitHub. The card shown with your reply only shows Built-in Git status — do not refer to a GitHub card or claim the card opens GitHub. {PRODUCT_NAME} does not create GitHub repositories itself; share createUrl so the person can open GitHub's new-repository page{filled} directly. Explain their options briefly: they can keep using Built-in Git (and export a copy to that GitHub repository from the project's Source settings), or switch the project's source to GitHub in Source settings (connecting GitHub first if needed) and choose the repository there."
            ))
        };
        result["projectId"] = json!(project);
        result["card"] = json!({"kind": "source", "projectId": project});
        return result;
    }
    if let Some(items) = result["newRepository"].as_array_mut() {
        let named = |item: &Value| {
            owner.is_some_and(|owner| {
                item["account"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case(owner))
            })
        };
        if items.iter().any(named) {
            items.retain(named);
        }
        for item in items.iter_mut() {
            if let (Some(name), Some(url)) = (name, item["createUrl"].as_str()) {
                item["createUrl"] = json!(format!("{url}&name={name}"));
            }
        }
    }
    let offered = result["newRepository"]
        .as_array()
        .is_some_and(|items| !items.is_empty());
    if offered && result["canConfigure"] == true {
        let built_in_git = if our_git_creation && result["sourceReady"] != true {
            format!(
                " The card can also create a {PRODUCT_NAME} Built-in Git repository at once, with no GitHub account; say so in the same sentence."
            )
        } else {
            String::new()
        };
        result["nextStep"] = json!(format!(
            "{PRODUCT_NAME} does not create GitHub repositories itself. The Source step shown with your reply opens GitHub's new-repository page{filled}; once the person creates it there and comes back, it is ready to save ({PRODUCT_NAME} adds a first commit to an empty repository).{built_in_git} Point to it in one short sentence; do not list its buttons. When replying in chat without an inline repository picker, also give the createUrl for their account and list the repositories again once they say it exists."
        ));
    } else if !offered && result["canConfigure"] == true {
        result["createUrl"] = json!(fallback_new_repository_url(name, owner));
        if source["githubConnected"] == false && source["appConfigured"] == true {
            let base = result["nextStep"].as_str().unwrap_or_default();
            result["nextStep"] = json!(format!(
                "{base} {PRODUCT_NAME} does not create GitHub repositories itself; once GitHub is connected, they can open GitHub's new-repository page{filled} from createUrl and choose the repository."
            ));
        }
    }
    result["projectId"] = json!(project);
    // The card offers a new repository even unnamed, on a project that already has repositories.
    let mut card = json!({"kind": "github", "projectId": project, "newRepository": {"name": name, "owner": owner}});
    if source["sourceReady"] != true && our_git_creation {
        card["ourGitCreationAvailable"] = json!(true);
    }
    result["card"] = card;
    result
}

/// The project Chief names, else the conversation's: one every reader of it may read.
async fn member(
    state: &AppState,
    ctx: &ExecutionContext,
    requested: Option<Uuid>,
) -> AppResult<Member> {
    let project_id = requested
        .or(ctx.project_id)
        .ok_or_else(|| AppError::Invalid("Choose a project first.".into()))?;
    let mut tx = state.pool.begin().await?;
    store::guard(state, &mut tx, ctx, project_id, "read", true).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project_id)
            .bind(ctx.organization_id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    Ok(Member {
        actor_id: ctx.actor_id,
        org_id: ctx.organization_id,
        project_id,
    })
}

/// The repositories a member's GitHub account reaches, private ones included, are shown only
/// in a conversation of theirs alone, as private memory is (`memory::Caller::private`).
async fn private(state: &AppState, ctx: &ExecutionContext) -> AppResult<()> {
    let own = match ctx.conversation_id {
        Some(conversation) => super::memory::own_session(state, ctx, conversation).await?,
        None => false,
    };
    if own || ctx.audience == [ctx.actor_id] {
        return Ok(());
    }
    Err(AppError::ForbiddenBecause(format!(
        "Other people read this conversation, so it does not show your GitHub repositories. Choose them in your own Chief conversation in {PRODUCT_NAME}."
    )))
}

/// System MCP finishes a GitHub reach refusal with its own authorization step; here that step
/// is the card's Reconnect GitHub.
fn reach(error: AppError) -> AppError {
    match error {
        AppError::SourceGitHubReach(message) => AppError::Invalid(format!(
            "{} The person reconnects GitHub using the Source step shown with your reply. Then list the repositories again.",
            message.trim_end_matches(':')
        )),
        other => other,
    }
}

const FACTS: &[&str] = &[
    "provider",
    "sourceReady",
    "sourceMissing",
    "githubConnected",
    "appConfigured",
    "githubUnavailable",
    "githubMemberAuthorized",
    "mustConnectGitHub",
    "githubLogin",
    "canConfigure",
    "repositoriesComplete",
];
const LISTS: &[(&str, &[&str])] = &[
    ("repositories", &["fullName", "baseBranch"]),
    ("waiting", &["fullName", "reason"]),
    (
        "available",
        &[
            "fullName",
            "account",
            "defaultBranch",
            "private",
            "selected",
            "baseBranch",
        ],
    ),
    ("unreachableAccounts", &["account", "reason", "retryable"]),
    ("newRepository", &["account", "createUrl"]),
];

fn pick(value: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some(((*key).to_owned(), value.get(*key)?.clone())))
        .collect()
}

/// Only named facts reach Chief: System MCP's steps name MCP paths, Settings pages, connect
/// links and the coding subscription, none of which apply in this chat.
fn for_chief(source: &Value) -> Value {
    let mut result = pick(source, FACTS);
    for (list, keys) in LISTS {
        if let Some(items) = source[*list].as_array() {
            let items = items.iter().map(|item| Value::Object(pick(item, keys)));
            result.insert((*list).to_owned(), Value::Array(items.collect()));
        }
    }
    let mut result = Value::Object(result);
    result["nextStep"] = json!(next_step(source));
    result
}

const CARD: &str = "The person finishes this with the Source step shown with your reply. Point to it in one short sentence. Do not list its buttons, paste links, send the person to Settings, or claim no card shows in chat.";

fn next_step(source: &Value) -> String {
    if source["provider"] == "our_git" {
        if source["sourceReady"] == false {
            return format!(
                "This project keeps its code in {PRODUCT_NAME} Built-in Git, but its repository is currently unavailable. Ask an organization admin to check its status. The card shown with your reply only shows Built-in Git status, not GitHub actions."
            );
        }
        return format!(
            "This project keeps its code in {PRODUCT_NAME} Built-in Git, not GitHub. Nothing needs connecting. The card shown with your reply only shows Built-in Git status, not GitHub actions. To keep a copy on GitHub, export it from the project's Source settings; to make GitHub the project's source instead, switch it there."
        );
    }
    let our_git_creation = source["ourGitCreationAvailable"] == true;
    let our_git_option = format!(
        " This project can also keep its code in {PRODUCT_NAME} Built-in Git with no GitHub account required. For GitLab, Bitbucket, or Gitea, keep the code in Built-in Git and export to that host."
    );
    if source["githubUnavailable"] == true {
        if our_git_creation && source["sourceReady"] != true {
            return format!(
                "GitHub cannot be reached now. Ask the person to try again in a minute.{our_git_option} {CARD}"
            );
        }
        return "GitHub cannot be reached now. Ask the person to try again in a minute.".into();
    }
    if source["appConfigured"] == false {
        if our_git_creation {
            return format!(
                "This {PRODUCT_NAME} installation has no usable GitHub app, so GitHub cannot connect yet.{our_git_option} {CARD}"
            );
        }
        return format!(
            "This {PRODUCT_NAME} installation has no usable GitHub app, so GitHub cannot connect yet. An installation administrator sets it up. Say this in one sentence."
        );
    }
    let step = if source["githubConnected"] == false {
        "The person connects GitHub on the account that owns the code in one step. Only an organization admin can connect it."
    } else if source["mustConnectGitHub"] == true {
        "GitHub is already connected for this organization. Only this person's own GitHub account is not linked yet: they link it once, so that the repositories they can push to show. Do not say GitHub itself needs connecting."
    } else if source["sourceReady"] == true {
        if source["canConfigure"] == true {
            "GitHub is connected and the repositories are chosen. The card lets the person change or add repositories. When they name existing repositories to add or change, list them with source_repositories_list and save the full set (keeping existing ones) with source_repositories_select. For a new repository, call source_repositories_new."
        } else {
            "GitHub is connected and the repositories are chosen. A member who manages this project's repositories can change them."
        }
    } else if source["canConfigure"] == true {
        "GitHub is connected; no GitHub step is missing. The person chooses repositories, or starts a new one: for a new repository, call source_repositories_new with the name they gave. When they name existing repositories, list them with source_repositories_list and save exactly those, plus any to keep, with source_repositories_select."
    } else {
        "A member who manages this project's repositories chooses them; this member cannot."
    };
    let built_in_git = if our_git_creation && source["sourceReady"] != true {
        our_git_option.as_str()
    } else {
        ""
    };
    format!("{step}{built_in_git} {CARD}")
}

const DEFAULT_CHANGES_LIMIT: usize = 25;
const MAX_CHANGES_LIMIT: usize = 50;
const MAX_DESCRIPTION_CHARS: usize = 500;
const MAX_FILES: usize = 100;
const MAX_DIFF_CHARS: usize = 8_000;
const MAX_DISCUSSION_ENTRIES: usize = 50;
const REVIEW_ACTION_NOTE: &str = "Chief cannot approve or merge changes; share the studioUrl (or pull request url) for an authorized member to review, approve, and merge in Hamster or GitHub.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListChangesInput {
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    states: Option<Vec<String>>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetChangeInput {
    change_id: String,
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default = "default_true")]
    include_diff: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommentChangeInput {
    change_id: String,
    operation_id: String,
    body: String,
    #[serde(default)]
    project_id: Option<Uuid>,
}

/// Shared conversations must not reveal source changes to recipients without `git_read`.
async fn audience_git_read(
    state: &AppState,
    ctx: &ExecutionContext,
    project_id: Uuid,
) -> AppResult<()> {
    for recipient in &ctx.audience {
        if *recipient != ctx.actor_id {
            state
                .authz
                .check(*recipient, ctx.organization_id, project_id, "git_read")
                .await?;
        }
    }
    Ok(())
}

fn truncate_chars(
    text: &str,
    max_chars: usize,
    prefer_line_boundary: bool,
) -> (String, bool, usize) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_owned(), false, total);
    }
    let slice: String = text.chars().take(max_chars).collect();
    let bounded = if prefer_line_boundary {
        match slice.rfind('\n') {
            Some(pos) if pos >= slice.len() / 2 => slice[..pos].to_owned(),
            _ => slice,
        }
    } else {
        slice
    };
    (bounded, true, total)
}

fn bound_change_summary(change: &mut Value, studio_url: String) {
    let Some(map) = change.as_object_mut() else {
        return;
    };
    map.insert("studioUrl".into(), json!(studio_url));
    map.remove("files");
    map.remove("diff");
    if let Some(desc) = map.get("description").and_then(Value::as_str) {
        let (bounded, truncated, _) = truncate_chars(desc, MAX_DESCRIPTION_CHARS, false);
        if truncated {
            map.insert("description".into(), json!(bounded));
            map.insert("descriptionTruncated".into(), json!(true));
        }
    }
}

fn bound_change_detail(
    change: &mut Value,
    studio_url: String,
    include_diff: bool,
    mut discussion: Vec<Value>,
    reviewers: Vec<Value>,
) {
    let Some(map) = change.as_object_mut() else {
        return;
    };
    map.insert("studioUrl".into(), json!(studio_url));
    if let Some(files) = map.get_mut("files").and_then(Value::as_array_mut) {
        let total = files.len();
        let truncated = total > MAX_FILES;
        files.truncate(MAX_FILES);
        for file in files.iter_mut() {
            if let Some(file_obj) = file.as_object_mut() {
                file_obj.remove("patch");
            }
        }
        map.insert("filesTotal".into(), json!(total));
        map.insert("filesTruncated".into(), json!(truncated));
    }
    if !include_diff {
        if let Some(diff) = map
            .remove("diff")
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            map.insert("diffTotalChars".into(), json!(diff.chars().count()));
        }
        map.insert("diffOmitted".into(), json!(true));
    } else if let Some(diff) = map.get("diff").and_then(Value::as_str) {
        let (bounded, truncated, total) = truncate_chars(diff, MAX_DIFF_CHARS, true);
        map.insert("diff".into(), json!(bounded));
        map.insert("diffTruncated".into(), json!(truncated));
        map.insert("diffTotalChars".into(), json!(total));
    }
    let discussion_truncated = discussion.len() > MAX_DISCUSSION_ENTRIES;
    if discussion_truncated {
        let drop_count = discussion.len() - MAX_DISCUSSION_ENTRIES;
        discussion.drain(..drop_count);
    }
    map.insert("discussion".into(), json!(discussion));
    map.insert("discussionTruncated".into(), json!(discussion_truncated));
    map.insert("reviewers".into(), json!(reviewers));
    map.insert("reviewAction".into(), json!(REVIEW_ACTION_NOTE));
}

async fn list_changes(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let args = super::projects::with_project_id(state, ctx, args).await?;
    let input: ListChangesInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Provide optional projectId, states (array of state names), and limit (1-50).".into(),
        )
    })?;
    crate::source::known_states(input.states.as_deref().unwrap_or_default())?;
    let limit = input
        .limit
        .unwrap_or(DEFAULT_CHANGES_LIMIT)
        .clamp(1, MAX_CHANGES_LIMIT);
    let (scoped_state, scoped_ctx) = if let Some(pid) = input.project_id
        && Some(pid) != ctx.project_id
    {
        let allowed = super::projects::AllowedProjects::load(state, ctx).await?;
        let recipients: Vec<Uuid> = std::iter::once(ctx.actor_id)
            .chain(ctx.audience.iter().copied())
            .collect();
        if !allowed
            .filter_permitted(&state.pool, &recipients, &[pid], "git_read")
            .await?
            .contains(&pid)
        {
            return Err(AppError::NotFound);
        }
        (
            allowed.state_for(state, pid)?,
            allowed.context_for(ctx, pid)?,
        )
    } else {
        (state.clone(), ctx.clone())
    };
    let member = member(&scoped_state, &scoped_ctx, input.project_id).await?;
    audience_git_read(&scoped_state, &scoped_ctx, member.project_id).await?;
    let mut listed = crate::source::changes_for_actor(
        &scoped_state,
        member.actor_id,
        member.org_id,
        member.project_id,
        input.states.as_deref().unwrap_or(&[]),
        Some(limit),
    )
    .await?;
    let origin = scoped_state.config.origin();
    let mut visible = Vec::new();
    for mut change in listed["changes"].as_array().cloned().unwrap_or_default() {
        if let Some(thread_id) = change["threadId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            && super::workspace::audience_read(&scoped_state, &scoped_ctx, thread_id)
                .await
                .is_err()
        {
            continue;
        }
        let id = change["id"].as_str().unwrap_or_default().to_owned();
        let studio_url = crate::system_mcp::links::change(origin, member.project_id, &id);
        bound_change_summary(&mut change, studio_url);
        visible.push(change);
    }
    listed["changes"] = json!(visible);
    listed["projectId"] = json!(member.project_id);
    listed["reviewAction"] = json!(REVIEW_ACTION_NOTE);
    Ok(listed)
}

/// The change ID as the change routes take it. A search hit names a raised change by its bare
/// UUID, so that form means the same change.
fn full_change_id(given: &str) -> std::borrow::Cow<'_, str> {
    match Uuid::parse_str(given) {
        Ok(id) => format!("submission:{id}").into(),
        Err(_) => given.into(),
    }
}

async fn get_change(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let args = super::projects::with_project_id(state, ctx, args).await?;
    let input: GetChangeInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid("Provide changeId and optional projectId and includeDiff.".into())
    })?;
    let change_id = input.change_id.trim();
    if change_id.is_empty() {
        return Err(AppError::Invalid("Provide changeId.".into()));
    }
    let change_id = full_change_id(change_id);
    let change_id = change_id.as_ref();
    let (scoped_state, scoped_ctx) = if let Some(pid) = input.project_id
        && Some(pid) != ctx.project_id
    {
        let allowed = super::projects::AllowedProjects::load(state, ctx).await?;
        let recipients: Vec<Uuid> = std::iter::once(ctx.actor_id)
            .chain(ctx.audience.iter().copied())
            .collect();
        if !allowed
            .filter_permitted(&state.pool, &recipients, &[pid], "git_read")
            .await?
            .contains(&pid)
        {
            return Err(AppError::NotFound);
        }
        (
            allowed.state_for(state, pid)?,
            allowed.context_for(ctx, pid)?,
        )
    } else {
        (state.clone(), ctx.clone())
    };
    let member = member(&scoped_state, &scoped_ctx, input.project_id).await?;
    audience_git_read(&scoped_state, &scoped_ctx, member.project_id).await?;
    let mut change = crate::source::change_for_actor(
        &scoped_state,
        member.actor_id,
        member.org_id,
        member.project_id,
        change_id,
    )
    .await?;
    if let Some(thread_id) = change["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    {
        super::workspace::audience_read(&scoped_state, &scoped_ctx, thread_id).await?;
    }
    let (discussion, reviewers) = {
        let mut conn = scoped_state.pool.acquire().await?;
        let discussion = crate::thread_conversation::subject_entries(
            &mut conn,
            member.org_id,
            crate::thread_conversation::Subject::Change(change_id),
        )
        .await?;
        let reviewers =
            crate::thread_conversation::operations::reviewers(&mut conn, member.org_id, change_id)
                .await?;
        (discussion, reviewers)
    };
    let studio_url = crate::system_mcp::links::change(
        scoped_state.config.origin(),
        member.project_id,
        change_id,
    );
    bound_change_detail(
        &mut change,
        studio_url,
        input.include_diff,
        discussion,
        reviewers,
    );
    change["projectId"] = json!(member.project_id);
    Ok(change)
}

async fn comment_change(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let input: CommentChangeInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid("Provide changeId, operationId, body and optional projectId.".into())
    })?;
    let change_id = input.change_id.trim();
    if change_id.is_empty() {
        return Err(AppError::Invalid("Provide changeId.".into()));
    }
    let member = member(state, ctx, input.project_id).await?;
    audience_git_read(state, ctx, member.project_id).await?;
    crate::thread_conversation::operations::native_comment_change(
        state,
        ctx,
        member.project_id,
        change_id,
        &input.operation_id,
        &input.body,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_named_by_its_bare_uuid_is_the_raised_change() {
        let id = "c7cf91a9-f035-876c-85b7-2c443fbefb24";
        assert_eq!(full_change_id(id), format!("submission:{id}"));
        for full in [format!("submission:{id}"), "github:acme/api#12".to_owned()] {
            assert_eq!(full_change_id(&full), full);
        }
    }

    /// Everything System MCP adds for its own clients stays out of what Chief reads.
    #[test]
    fn chief_reads_facts_without_settings_or_mcp_steps() {
        let source = json!({
            "provider": "github", "sourceReady": false, "githubConnected": true,
            "appConfigured": true, "canConfigure": true, "githubLogin": "octo",
            "ourGitCreationAvailable": true,
            "sourceMissing": ["Choose the repositories available to this project."],
            "studioUrl": "https://h.test/#settings/projects/p/source",
            "nextStep": "Call update github/installations, or send the Settings link.",
            "refreshStep": {"tool": "read", "path": "source/repositories", "page": "#settings/personal-source"},
            "githubConnectLink": "unopened", "githubDeviceCode": "waiting",
            "subscription": {"connected": false}, "exports": [{"remote": "x"}],
            "repositories": [{"fullName": "a/b", "baseBranch": "main", "cloneUrl": "https://h.test/git/a/b.git"}],
            "waiting": [{"fullName": "a/b", "reason": "binder_gone", "nextStep": {"path": "source/repositories"}}],
            "available": [{"fullName": "a/c", "account": "a", "defaultBranch": "main", "private": true, "selected": false, "baseBranch": null, "installationId": 7}],
            "unreachableAccounts": [{"account": "z", "reason": "rate_limited", "retryable": true, "nextStep": {"tool": "update"}}],
            "newRepository": [{"account": "a", "createUrl": "https://github.com/new?owner=a", "shareWithAppUrl": "https://github.com/apps/x/installations/new", "installationId": 7}],
            "newRepositoryRefresh": {"tool": "update", "path": "github/installations"},
            "availableNote": "read source?wait=github",
        });
        let chief = for_chief(&source);
        let text = chief.to_string();
        for leak in [
            "#settings",
            "studioUrl",
            "source/",
            "github/installations",
            "Studio",
            "Supabuild",
            "installationId",
            "cloneUrl",
            "shareWithAppUrl",
            "subscription",
            "exports",
            "ConnectLink",
            "DeviceCode",
        ] {
            assert!(!text.contains(leak), "{leak} in {text}");
        }
        assert_eq!(chief["githubLogin"], "octo");
        assert!(
            chief.get("ourGitCreationAvailable").is_none(),
            "internal ourGitCreationAvailable must not leak into Chief's top-level facts"
        );
        assert_eq!(chief["available"][0]["fullName"], "a/c");
        assert_eq!(
            chief["waiting"][0],
            json!({"fullName": "a/b", "reason": "binder_gone"})
        );
        assert_eq!(
            chief["newRepository"][0]["createUrl"],
            "https://github.com/new?owner=a"
        );
    }

    /// A named new repository fills GitHub's page for the named account, and the card gets the name.
    #[test]
    fn a_new_repository_opens_githubs_page_with_the_name_filled_in() {
        let source = json!({
            "provider": "github", "sourceReady": false, "canConfigure": true, "ourGitCreationAvailable": true,
            "newRepository": [
                {"account": "acme", "createUrl": "https://github.com/new?owner=acme&visibility=private"},
                {"account": "octo", "createUrl": "https://github.com/new?owner=octo&visibility=private"},
            ],
        });
        let project = Uuid::new_v4();
        let named = new_repository(&source, project, Some("web"), Some("ACME"));
        assert_eq!(
            named["newRepository"],
            json!([{"account": "acme", "createUrl": "https://github.com/new?owner=acme&visibility=private&name=web"}])
        );
        assert_eq!(
            named["card"],
            json!({"kind": "github", "projectId": project, "newRepository": {"name": "web", "owner": "ACME"}, "ourGitCreationAvailable": true})
        );
        let step = named["nextStep"].as_str().unwrap();
        assert!(
            step.contains("does not create GitHub repositories") && step.contains("Built-in Git"),
            "{step}"
        );
        // An account that is not connected keeps every connected one; no name leaves the pages as they are.
        let unnamed = new_repository(&source, project, None, Some("stranger"));
        assert_eq!(unnamed["newRepository"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            unnamed["newRepository"][0]["createUrl"],
            "https://github.com/new?owner=acme&visibility=private"
        );
        assert_eq!(
            unnamed["card"]["newRepository"],
            json!({"name": null, "owner": "stranger"})
        );
        for bad in ["..", "has space", "a/b", "x&y=1"] {
            assert!(
                matches!(new_name(Some(bad)), Err(AppError::Invalid(_))),
                "{bad}"
            );
        }
        assert_eq!(new_name(Some("  ")).unwrap(), None);
    }

    #[test]
    fn every_next_step_avoids_settings() {
        for source in [
            json!({"provider": "our_git", "sourceReady": true}),
            json!({"provider": "our_git", "sourceReady": false}),
            json!({"provider": "github", "githubUnavailable": true}),
            json!({"provider": "github", "githubUnavailable": true, "ourGitCreationAvailable": true}),
            json!({"provider": "github", "appConfigured": false}),
            json!({"provider": "github", "appConfigured": false, "ourGitCreationAvailable": true}),
            json!({"provider": "github", "appConfigured": true, "githubConnected": false}),
            json!({"provider": "github", "appConfigured": true, "githubConnected": false, "ourGitCreationAvailable": true}),
            json!({"provider": "github", "githubConnected": true, "mustConnectGitHub": true}),
            json!({"provider": "github", "githubConnected": true, "sourceReady": true}),
            json!({"provider": "github", "githubConnected": true, "canConfigure": true}),
            json!({"provider": "github", "githubConnected": true, "canConfigure": true, "ourGitCreationAvailable": true}),
            json!({"provider": "github", "githubConnected": true, "canConfigure": false}),
        ] {
            let step = next_step(&source);
            assert!(
                !step.contains("#settings") && !step.contains("Studio"),
                "{step}"
            );
            assert!(
                !step.contains("go to Settings") && !step.contains("in Settings"),
                "{step}"
            );
        }
    }

    /// Edwin's live test: GitHub connected and linked, nothing chosen yet.
    #[test]
    fn connected_github_with_nothing_chosen_never_asks_to_connect() {
        let step = next_step(&json!({
            "provider": "github", "sourceReady": false, "appConfigured": true, "githubConnected": true,
            "githubMemberAuthorized": true, "mustConnectGitHub": false, "canConfigure": true,
            "sourceMissing": ["Choose the repositories available to this project."],
        }));
        assert!(
            step.starts_with("GitHub is connected") && step.contains("source_repositories_new"),
            "{step}"
        );
        assert!(
            !step.contains("connects their own")
                && !step.contains("connects GitHub on the account"),
            "{step}"
        );
    }

    #[test]
    fn source_ready_with_can_configure_tells_chief_how_to_add_or_change_repos() {
        let configurable = next_step(&json!({
            "provider": "github", "sourceReady": true, "appConfigured": true,
            "githubConnected": true, "canConfigure": true,
        }));
        assert!(
            configurable.contains("source_repositories_list")
                && configurable.contains("source_repositories_select")
                && configurable.contains("source_repositories_new"),
            "{configurable}"
        );
        let readonly = next_step(&json!({
            "provider": "github", "sourceReady": true, "appConfigured": true,
            "githubConnected": true, "canConfigure": false,
        }));
        assert!(
            !readonly.contains("source_repositories_select"),
            "{readonly}"
        );
    }

    #[test]
    fn built_in_git_new_repository_prefills_github_url_and_hides_internal_fields() {
        let source = json!({
            "provider": "our_git",
            "sourceReady": true,
            "canConfigure": true,
            "ourGitCreationAvailable": true,
        });
        let project = Uuid::new_v4();
        let res = new_repository(&source, project, Some("demo-web"), None);
        assert_eq!(
            res["createUrl"],
            "https://github.com/new?visibility=private&name=demo-web"
        );
        assert_eq!(res["card"], json!({"kind": "source", "projectId": project}));
        assert!(
            !res.to_string().contains("ourGitCreationAvailable"),
            "internal field leaked: {res}"
        );
        let step = res["nextStep"].as_str().unwrap();
        assert!(step.contains("Built-in Git"), "{step}");
        assert!(step.contains("createUrl"), "{step}");
        assert!(step.contains("do not refer to a GitHub card"), "{step}");
    }

    #[test]
    fn built_in_git_next_step_names_where_github_happens() {
        let step = next_step(&json!({"provider": "our_git", "sourceReady": true}));
        assert!(step.contains("Nothing needs connecting"), "{step}");
        assert!(step.contains("Source settings"), "{step}");
        assert!(step.contains("export"), "{step}");
        assert!(step.contains("switch"), "{step}");
    }

    #[test]
    fn built_in_git_next_step_handles_unavailable_and_creation_available() {
        let unavailable = next_step(&json!({"provider": "our_git", "sourceReady": false}));
        assert!(
            !unavailable.contains("Nothing needs connecting"),
            "{unavailable}"
        );
        assert!(unavailable.contains("unavailable"), "{unavailable}");

        let empty_with_our_git = next_step(&json!({
            "provider": "github", "sourceReady": false, "appConfigured": true,
            "githubConnected": false, "ourGitCreationAvailable": true
        }));
        assert!(
            empty_with_our_git.contains("Built-in Git"),
            "{empty_with_our_git}"
        );
        assert!(
            empty_with_our_git.contains("GitLab"),
            "{empty_with_our_git}"
        );

        let no_github_app = next_step(&json!({
            "provider": "github", "sourceReady": false, "appConfigured": false,
            "ourGitCreationAvailable": true
        }));
        assert!(no_github_app.contains("Built-in Git"), "{no_github_app}");
        assert!(no_github_app.contains("Source step"), "{no_github_app}");
    }

    #[test]
    fn github_connect_guidance_uses_one_step_copy_and_neutral_surface_wording() {
        let step = next_step(&json!({
            "provider": "github",
            "sourceReady": false,
            "appConfigured": true,
            "githubConnected": false
        }));
        assert!(step.contains("in one step"), "{step}");
        assert!(!step.contains("then connects it"), "{step}");
        assert!(
            !step.contains("In Slack or another chat no card shows"),
            "ac929cc7 forbids claiming no card shows in Slack: {step}"
        );
        assert!(step.contains("Source step shown with your reply"), "{step}");

        let err = reach(AppError::SourceGitHubReach("Reconnect required:".into()));
        let msg = err.to_string();
        assert!(
            !msg.contains("in Slack or another chat"),
            "reach error should stay surface-neutral: {msg}"
        );
        assert!(msg.contains("Source step shown with your reply"), "{msg}");
    }

    /// Chief reads only what its member may, and a shared conversation never shows the
    /// member's GitHub reach.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_chief_source_is_fail_closed() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chief_source", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let (project, reader, role) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Chief source','chief-source')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            // A reader of the project who does not choose its repositories.
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Fixture reader')").bind(reader).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(reader).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
                .bind(role).bind(org).bind(format!("Fixture {role}")).bind(vec!["read"]).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
                .bind(Uuid::new_v4()).bind(org).bind(reader).bind(role).execute(&pool).await?;
            let own = super::super::browser_context(&state, owner, org, None).await?;
            let theirs = super::super::browser_context(&state, reader, org, None).await?;
            let args = json!({"projectId": project});
            let pick = json!({"projectId": project, "repositories": ["acme/one"]});

            let read = execute(&state, &own, "source.readiness", args.clone()).await?;
            assert_eq!(read["projectId"], json!(project));
            assert_eq!(read["provider"], "github");
            assert!(read["nextStep"].is_string(), "{read}");
            for leak in ["#settings", "studioUrl", "source/", "Studio"] {
                assert!(!read.to_string().contains(leak), "{leak} in {read}");
            }
            assert!(execute(&state, &theirs, "source.readiness", args.clone()).await.is_ok());
            let new = json!({"projectId": project, "name": "web"});
            for (capability, input) in [("source.repositories.list", &args), ("source.repositories.select", &pick), ("source.repositories.new", &new)] {
                let refused = execute(&state, &theirs, capability, input.clone()).await;
                assert!(matches!(refused, Err(AppError::Forbidden)), "{capability}: {refused:?}");
                let mut shared = own.clone();
                shared.audience = vec![owner, reader];
                let refused = execute(&state, &shared, capability, input.clone()).await;
                assert!(matches!(refused, Err(AppError::ForbiddenBecause(_))), "{capability}: {refused:?}");
            }
            // A live web Chief turn: the person's own private conversation in the project, with
            // its context built as the native operation route builds it.
            let conversation = Uuid::new_v4();
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$4,$2,'conversation',true,$3)")
                .bind(conversation).bind(org).bind(owner).bind(project).execute(&mut *tx).await?;
            state.authz.grant_owner_in_tx(&mut tx, org, conversation, owner).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$5,$3,$4,'system-agent')")
                .bind(conversation).bind(org).bind(owner).bind(format!("test-{conversation}")).bind(project).execute(&mut *tx).await?;
            tx.commit().await?;
            let mut turn = super::super::browser_context(&state, owner, org, Some(conversation)).await?;
            turn.conversation_id = Some(conversation);
            turn.project_id = Some(project);
            super::super::chat_audience(&state, &mut turn, conversation).await?;
            let read = execute(&state, &turn, "source.readiness", json!({})).await?;
            assert_eq!(read["projectId"], json!(project));
            // The privacy gate lets the owner through; this test has no GitHub App, so the
            // list then stops at GitHub itself.
            let listed = execute(&state, &turn, "source.repositories.list", json!({})).await;
            assert!(matches!(listed, Ok(_) | Err(AppError::Unavailable(_))), "{listed:?}");
            // A new repository never dead-ends: without a GitHub App here, readiness answers.
            let new = execute(&state, &turn, "source.repositories.new", json!({"name": "web"})).await?;
            assert_eq!(new["card"], json!({"kind": "github", "projectId": project, "newRepository": {"name": "web", "owner": null}}));
            assert_eq!(new["provider"], "github");
            assert!(new["nextStep"].as_str().is_some_and(|step| !step.is_empty()), "{new}");
            eprintln!("source.repositories.new without a GitHub App: {new}");

            let elsewhere = execute(&state, &own, "source.readiness", json!({"projectId": Uuid::new_v4()})).await;
            assert!(matches!(elsewhere, Err(AppError::Forbidden | AppError::NotFound)), "{elsewhere:?}");
            Ok(())
        })
        .await
    }

    #[test]
    fn bound_change_detail_caps_diff_files_and_discussion_and_forbids_auto_merge() {
        let huge_diff = (0..2500)
            .map(|i| format!("+line {i}: some diff content that repeats\n"))
            .collect::<String>();
        assert!(huge_diff.len() > 100_000);
        let many_files: Vec<Value> = (0..130)
            .map(|i| {
                json!({
                    "path": format!("src/file_{i}.rs"),
                    "status": "modified",
                    "additions": 3,
                    "deletions": 1,
                    "patch": "+giant per-file patch should be stripped"
                })
            })
            .collect();
        let many_comments: Vec<Value> = (0..65)
            .map(|i| json!({"id": format!("c-{i}"), "body": format!("comment {i}")}))
            .collect();
        let mut change = json!({
            "id": "submission:123",
            "provider": "our_git",
            "title": "Add wave 2",
            "state": "awaiting_review",
            "files": many_files,
            "diff": huge_diff,
            "checks": [{"name": "ci", "status": "passed"}],
            "merge": {"baseSha": "abc", "clean": true},
        });
        bound_change_detail(
            &mut change,
            "https://h.test/#projects/p/changes/submission%3A123".into(),
            true,
            many_comments.clone(),
            vec![json!({"memberId": "u1", "name": "Alice"})],
        );
        assert_eq!(change["filesTotal"], 130);
        assert_eq!(change["filesTruncated"], true);
        let files = change["files"].as_array().unwrap();
        assert_eq!(files.len(), MAX_FILES);
        assert!(files.iter().all(|f| f.get("patch").is_none()));
        assert_eq!(change["diffTruncated"], true);
        assert!(change["diffTotalChars"].as_u64().unwrap() > 100_000);
        let bounded_diff = change["diff"].as_str().unwrap();
        assert!(bounded_diff.chars().count() <= MAX_DIFF_CHARS);
        assert_eq!(change["discussionTruncated"], true);
        let discussion = change["discussion"].as_array().unwrap();
        assert_eq!(discussion.len(), MAX_DISCUSSION_ENTRIES);
        assert_eq!(discussion.last().unwrap()["id"], "c-64");
        assert!(
            change["reviewAction"]
                .as_str()
                .unwrap()
                .contains("cannot approve or merge")
        );

        let mut omitted = json!({"id": "submission:123", "diff": "small diff"});
        bound_change_detail(
            &mut omitted,
            "https://h.test/#projects/p/changes/submission%3A123".into(),
            false,
            vec![],
            vec![],
        );
        assert!(omitted.get("diff").is_none());
        assert_eq!(omitted["diffOmitted"], true);
        assert_eq!(omitted["diffTotalChars"], 10);
    }

    #[test]
    fn bound_change_summary_strips_diff_and_files_and_caps_description() {
        let mut change = json!({
            "id": "submission:1",
            "title": "Summary",
            "description": "a".repeat(800),
            "files": [{"path": "a.rs"}],
            "diff": "+hello",
        });
        bound_change_summary(&mut change, "https://h.test/change".into());
        assert!(change.get("files").is_none());
        assert!(change.get("diff").is_none());
        assert_eq!(change["studioUrl"], "https://h.test/change");
        assert_eq!(change["descriptionTruncated"], true);
        assert_eq!(
            change["description"].as_str().unwrap().chars().count(),
            MAX_DESCRIPTION_CHARS
        );
    }

    #[test]
    fn source_changes_inputs_reject_unknown_fields() {
        let null_states: ListChangesInput =
            serde_json::from_value(json!({"states": null, "limit": 10})).unwrap();
        assert!(null_states.states.is_none());
        assert_eq!(null_states.limit, Some(10));
        assert!(serde_json::from_value::<ListChangesInput>(json!({"actorId": "forged"})).is_err());
        assert!(
            serde_json::from_value::<GetChangeInput>(
                json!({"changeId": "submission:1", "approved": true})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<CommentChangeInput>(json!({
                "changeId": "submission:1",
                "operationId": "op-1",
                "body": "LGTM",
                "merge": true
            }))
            .is_err()
        );
    }
}
