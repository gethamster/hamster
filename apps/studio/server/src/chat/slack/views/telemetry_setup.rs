//! Set it up: error telemetry from a Slack answer. Chief's telemetry guide names the project;
//! Studio posts a card under the answer, opens a dialog for an admin, and on submit adds the
//! application as that admin, opens a thread that adds OpenTelemetry unless the code already
//! exports it, and says where the key goes. The key itself stays sealed in Hamster
//! (`telemetry::setups`), never in Slack.
mod incidents;
mod told;
mod watch;

use super::*;
use crate::chat::card_render::SLACK_SELECT_MAX_OPTIONS;
use crate::chat::project_routing::{WRONG_PROJECT, readable_rows};
use crate::system_mcp::links::{self, ProjectSettingsPage};
use crate::telemetry::{
    self, RepositoryChoice,
    application::{NAME_MAX, NewApplication},
    exporter,
    host::{self, Host},
    setups::{self, NewSetup, Reading, Setup},
};
use studio_core::PRODUCT_NAME;

pub(crate) use watch::run as watch;

pub(crate) const SET_UP: &str = "hamster_telemetry_set_up";
pub(crate) const NOT_NOW: &str = "hamster_telemetry_not_now";
/// In a failure's reply, only while the card has its buttons ([`finish`]).
const PRESS_AGAIN: &str = "Press the button again";
/// What a member who is not a project admin sees, only them, when they press Not now.
pub(crate) const NOT_NOW_REFUSED: &str =
    "Only a project admin can dismiss this offer. It stays for them.";
pub(crate) const CHECK: &str = "hamster_telemetry_check";
pub(crate) const REVOKE: &str = "hamster_telemetry_revoke";
/// The dialog's Environment field, which redraws its incident choices ([`environment_changed`]).
pub(super) const ENVIRONMENT: &str = "environment";
pub(crate) const OPEN_THREAD: &str = "hamster_telemetry_open_thread";
/// The card's buttons. After a space comes the repository the person named ([`option_value`]),
/// or [`UNMATCHED`], so the dialog opens on it or on none.
const CARD_BLOCK: &str = "telemetry_setup";
/// No repository has this name.
const UNMATCHED: &str = "?";

pub(super) fn handles(key: &str) -> bool {
    matches!(
        key,
        SET_UP | NOT_NOW | CHECK | REVOKE | OPEN_THREAD | ENVIRONMENT
    )
}

/// Buttons that act at once instead of opening the dialog.
pub(super) fn acts_inline(action: &str) -> bool {
    matches!(action, NOT_NOW | CHECK | REVOKE | OPEN_THREAD)
}

/// "Maya Lee", "Maya Lee or Sam Ortiz", "Ann, Maya Lee or Sam Ortiz"; none: "A project admin".
fn names(admins: &[String]) -> String {
    match admins.split_last() {
        None => "A project admin".into(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

/// What the setup button carries. Without an application it is the project's ID alone, as on
/// cards from before.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Pressed {
    project: Uuid,
    #[serde(default)]
    application: NewApplication,
    /// The project has an application already, so the card offers another.
    #[serde(default)]
    another: bool,
}

impl Pressed {
    fn read(value: &Value) -> Option<Self> {
        match id(value) {
            Some(project) => Some(Self {
                project,
                ..Self::default()
            }),
            None => serde_json::from_str(word(value)?).ok(),
        }
    }
}

/// What the card under a telemetry answer needs.
pub(crate) struct CardFacts {
    pub project: Uuid,
    pub project_name: String,
    pub repository: RepositoryChoice,
    /// The person named it, so the dialog the button opens has it selected.
    pub named: bool,
    pub admins: Vec<String>,
    pub asker: Asker,
    /// The application the person asked to add, which the dialog opens with.
    pub application: Option<NewApplication>,
    /// The project has an application already, so the card offers another.
    pub another: bool,
    /// The asker can use another project, so the card says how to correct this one. The question
    /// about another application says it itself, when the project is a guess.
    pub other_projects: bool,
}

/// Who reads the answer the card goes under.
#[derive(Clone, Copy)]
pub(crate) struct Asker {
    /// Only the asker reads this conversation.
    pub direct: bool,
    /// The asker may add an application.
    pub is_admin: bool,
    /// This installation can keep the new application's token, which the dialog needs.
    pub keeps_tokens: bool,
}

impl Asker {
    /// Whether the card has its setup button. The one rule for the button and the short answer
    /// above it (`setup_help::telemetry_help`), so nobody gets that answer without a button.
    pub(crate) fn sees_set_up(self) -> bool {
        self.keeps_tokens && (!self.direct || self.is_admin)
    }
}

async fn is_project_admin(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> bool {
    state
        .authz
        .permissions(actor, org, project, &["manage_access"])
        .await
        .is_ok_and(|perms| perms.allows("manage_access"))
}

/// The Slack reader of this turn's answer, when Studio can post a card with buttons under it.
/// `None` for a turn typed in Hamster or sent over MCP, also in a conversation from Slack:
/// its latest message, not the conversation, says where the answer is read.
pub(crate) async fn asker(
    state: &AppState,
    conversation: Option<Uuid>,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Option<Asker>> {
    let place: Option<String> = sqlx::query_scalar(
        "SELECT (SELECT o.request->'chat'->>'place' FROM backend_operations o \
           WHERE o.org_id=$2 AND o.resource_id=$1 AND o.action='agent_message' \
           ORDER BY o.created_at DESC LIMIT 1) \
         WHERE EXISTS(SELECT 1 FROM chat_asks a JOIN chat_installs i ON i.id=a.install_id \
           WHERE a.invocation_id=$1 AND i.revoked_at IS NULL AND i.app_version>=$3)",
    )
    .bind(conversation)
    .bind(org)
    .bind(crate::chat::slack::MANIFEST_VERSION_ACTIONS)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let direct = match place.as_deref() {
        Some("direct") => true,
        Some("channel" | "sync") => false,
        _ => return Ok(None),
    };
    Ok(Some(Asker {
        direct,
        is_admin: is_project_admin(state, actor, org, project).await,
        keeps_tokens: crate::variables::sealed::available(),
    }))
}

/// The card's text and blocks. The button names the project, so pressing it confirms the project.
/// It is never shown to the one reader who cannot use it:
/// a direct message to a member who is not an admin gets the admins' names only.
pub(crate) fn card(facts: &CardFacts) -> (String, Vec<Value>) {
    let project_name = crate::chat::slack::escaped(&facts.project_name);
    // The answer above asked about this application, so the card and its button name it.
    let add = match &facts.application {
        Some(new) if facts.another => {
            // The card's form cannot add an environment it does not have.
            let mut new = new.clone();
            if new.settings_environment().is_some() {
                new.environment = None;
            }
            format!("add {}", crate::chat::slack::escaped(&new.as_another()))
        }
        _ => "add an application".into(),
    };
    let offer = match &facts.repository {
        RepositoryChoice::One(repo) => format!(
            "Signals is on for {project_name}. I can {add}, open a thread that adds OpenTelemetry to `{}`, and tell you here when the first errors arrive.",
            repo.label
        ),
        RepositoryChoice::Several => format!(
            "Signals is on for {project_name}. You choose the repository your app runs from. I can {add}, open a thread that adds OpenTelemetry to that repository, and tell you here when the first errors arrive.",
        ),
        RepositoryChoice::Unmatched => format!(
            "Signals is on for {project_name}. The repository you named is not connected to this project, so you choose another. I can {add}, open a thread that adds OpenTelemetry to that repository, and tell you here when the first errors arrive.",
        ),
        RepositoryChoice::None => format!(
            "Signals is on for {project_name}. I can {add} and tell you here when its first telemetry arrives.",
        ),
    };
    let only_admins = format!(
        "Only a project admin can set this up: {}.",
        names(&facts.admins)
    );
    let mut blocks =
        vec![json!({"type":"section","text":{"type":"mrkdwn","text":cut(&offer, 2900)}})];
    let context =
        |text: &str| json!({"type":"context","elements":[{"type":"plain_text","text":text}]});
    if !facts.asker.sees_set_up() {
        blocks.push(context(&only_admins));
        return (format!("{offer} {only_admins}"), blocks);
    }
    let project = facts.project.to_string();
    let pressed = match &facts.application {
        Some(application) => json!(Pressed {
            project: facts.project,
            application: application.clone(),
            another: facts.another,
        })
        .to_string(),
        None => project.clone(),
    };
    let block = match &facts.repository {
        RepositoryChoice::One(repo) if facts.named => {
            format!("{CARD_BLOCK} {}", option_value(&repo.full_name))
        }
        RepositoryChoice::Unmatched => format!("{CARD_BLOCK} {UNMATCHED}"),
        _ => CARD_BLOCK.into(),
    };
    // Plain text, which Slack never reads as a mention or link. A button takes 75 characters.
    let another = |what: &str| format!("Add {what} to {}", facts.project_name);
    let label = match &facts.application {
        // Too long a name would cut the project off, which the press confirms.
        Some(NewApplication {
            name: Some(name), ..
        }) if facts.another && another(name).chars().count() <= 75 => another(name),
        _ if facts.another => another("another application"),
        _ => format!("Set up in {}", facts.project_name),
    };
    let mut set_up = button(&cut(&label, 75), SET_UP, &pressed);
    set_up["style"] = json!("primary");
    blocks.push(json!({"type":"actions","block_id":block,"elements":[
        set_up, button("Not now", NOT_NOW, &project)]}));
    if !(facts.asker.direct && facts.asker.is_admin) {
        blocks.push(context(&only_admins));
    }
    if facts.other_projects && !facts.another {
        blocks.push(context(WRONG_PROJECT));
    }
    (offer, blocks)
}

/// The card for a completed Chief answer whose telemetry guide offered Set it up, built from
/// what Studio reads now, and whether it has the setup button. An error says why there is none.
async fn reply_card(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    conversation: &str,
    setup: &Value,
) -> AppResult<(String, Vec<Value>, bool)> {
    let no_card = |why: &str| AppError::Unavailable(why.into());
    if install.app_version < crate::chat::slack::MANIFEST_VERSION_ACTIONS {
        return Err(no_card("the installed Slack app has no buttons"));
    }
    let project = id(&setup["projectId"]).ok_or_else(|| no_card("the guide named no project"))?;
    if project != grant.project_id {
        return Err(no_card("the conversation moved to another project"));
    }
    let org = grant.org_id;
    let asker = Asker {
        direct: install.provider.private_conversation(conversation),
        is_admin: is_project_admin(state, grant.actor_id, org, project).await,
        keeps_tokens: crate::variables::sealed::available(),
    };
    if !asker.keeps_tokens {
        return Err(no_card("this installation cannot keep a new token"));
    }
    let repositories = telemetry::connected_repositories(&state.pool, org, project).await?;
    let named = setup["repository"].as_str();
    let (text, blocks) = card(&CardFacts {
        project,
        project_name: project_name(state, org, project)
            .await?
            .ok_or(AppError::NotFound)?,
        repository: RepositoryChoice::of(&repositories, named),
        named: named.is_some(),
        admins: telemetry::admin_names(&state.pool, org, project).await,
        asker,
        application: serde_json::from_value(setup["newApplication"].clone()).unwrap_or(None),
        another: setup["another"] == telemetry::ANOTHER,
        other_projects: readable_rows(state, grant.actor_id, org, None).await?.len() > 1,
    });
    Ok((text, blocks, asker.sees_set_up()))
}

/// Posts the card under a completed Chief answer whose telemetry guide offered Set it up.
pub(crate) async fn post_card(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    conversation: &str,
    thread: &str,
    result: &Value,
) {
    let setup = &result["telemetrySetup"];
    if setup.is_null() {
        return;
    }
    let card = reply_card(state, install, grant, conversation, setup).await;
    send_card(install, conversation, thread, card, setup["guide"].as_str()).await;
}

/// Posts `card`. `guide` is the full guide when the answer above was short: that answer points
/// at the button, so without a button in the thread the full guide follows instead.
async fn send_card(
    install: &Install,
    conversation: &str,
    thread: &str,
    card: AppResult<(String, Vec<Value>, bool)>,
    guide: Option<&str>,
) {
    let button = match card {
        Ok((text, blocks, button)) => {
            match api::post_in_thread(&install.token, conversation, thread, &text, blocks).await {
                Ok(()) => button,
                Err(error) => {
                    tracing::warn!(%error, install = %install.id, "slack telemetry setup card not posted");
                    false
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error, install = %install.id, "slack telemetry setup card not built");
            false
        }
    };
    if button {
        return;
    }
    let Some(guide) = guide else { return };
    let blocks =
        crate::chat::slack::ask_reply_blocks(guide, &[], None, None, None).unwrap_or_default();
    if let Err(error) =
        api::post_in_thread(&install.token, conversation, thread, guide, blocks).await
    {
        tracing::warn!(%error, install = %install.id, "slack telemetry guide not posted in place of the card");
    }
}

async fn project_name(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
            .bind(project)
            .bind(org)
            .fetch_optional(&state.pool)
            .await?,
    )
}

/// The dialog. Every check runs again on submit.
pub(super) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let Pressed {
        project,
        application,
        another,
    } = Pressed::read(&raw["actions"][0]["value"]).ok_or(AppError::Forbidden)?;
    let named = word(&raw["actions"][0]["block_id"])
        .and_then(|block| block.split_once(' '))
        .map(|(_, named)| named);
    let grant = grant(state, install.id, user, project, person.connection).await?;
    let org = grant.org_id;
    if let Some(refusal) = admin_refusal(state, &grant, project).await? {
        return Ok(notice(&refusal));
    }
    if !crate::variables::sealed::available() {
        return Ok(link_notice(&format!(
            "{PRODUCT_NAME} cannot keep a new token safely on this installation yet. Add the application in <{}|Settings → Telemetry>.",
            telemetry::telemetry_link(state, project)
        )));
    }
    let project_name = project_name(state, org, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut repositories = telemetry::connected_repositories(&state.pool, org, project).await?;
    // The person names the application: a repository's name is often not the app's.
    let mut name = json!({"type":"plain_text_input","action_id":"name","max_length":NAME_MAX,
        "placeholder":plain("card-check")});
    if let Some(given) = &application.name {
        name["initial_value"] = json!(given);
    }
    // Nothing is chosen for an environment this dialog does not have: production would be wrong.
    let elsewhere = application.settings_environment();
    let chosen = match (elsewhere, application.environment.as_deref()) {
        (Some(_), _) => "",
        (None, given) => given.unwrap_or("production"),
    };
    let environments = telemetry::application::ENVIRONMENTS
        .iter()
        .map(|env| option(env, env))
        .collect();
    let mut environment = input(
        "Environment",
        select(ENVIRONMENT, environments, Some(chosen)),
        false,
    );
    environment["dispatch_action"] = json!(true);
    let mut blocks = vec![
        section(&format!("Project: {project_name}")),
        input("Application", name, false),
        environment,
    ];
    if let Some(environment) = elsewhere {
        blocks.push(json!({"type":"context","elements":[{"type":"mrkdwn","text":format!(
            "This form does not have the `{environment}` environment. To use it, add the application in <{}|Settings → Telemetry>, where the form is filled in.",
            application.form_link(&telemetry::telemetry_link(state, project))
        )}]}));
    }
    if !repositories.is_empty() {
        let selected = match named {
            Some(named) => repositories
                .iter()
                .find(|repo| option_value(&repo.full_name) == named)
                .map(|repo| repo.full_name.clone()),
            None => match RepositoryChoice::of(&repositories, None) {
                RepositoryChoice::One(repo) => Some(repo.full_name),
                _ => None,
            },
        };
        // First, so it is always among the ones Slack takes.
        repositories.sort_by_key(|repo| Some(&repo.full_name) != selected.as_ref());
        let choices = repositories
            .iter()
            .take(SLACK_SELECT_MAX_OPTIONS)
            .map(|repo| option(&repo.label, &option_value(&repo.full_name)))
            .collect();
        blocks.push(input(
            "Repository",
            select(
                "repository",
                choices,
                selected.as_deref().map(option_value).as_deref(),
            ),
            false,
        ));
        if repositories.len() > SLACK_SELECT_MAX_OPTIONS {
            blocks.push(json!({"type":"context","elements":[{"type":"mrkdwn","text":format!(
                "This list shows {SLACK_SELECT_MAX_OPTIONS} of {} repositories. If yours is missing, add the application in <{}|Settings → Telemetry>.",
                repositories.len(),
                telemetry::telemetry_link(state, project)
            )}]}));
        }
    }
    blocks.extend(incidents::blocks(state, &grant, &project_name, chosen).await);
    blocks.push(json!({"type":"context","elements":[{"type":"plain_text","text":format!(
        "{PRODUCT_NAME} creates a token for this application. You see it in {PRODUCT_NAME}, never in Slack.")}]}));
    dialog(
        Form {
            user: user.to_owned(),
            connection: grant.id,
            request: Request::TelemetrySetUp {
                project,
                source: clicked_thread(raw),
                card: word(&raw["message"]["ts"]).map(str::to_owned),
                another,
            },
        },
        blocks,
    )
}

fn dialog(form: Form, blocks: Vec<Value>) -> AppResult<Value> {
    modal(form, "Set up error telemetry", "Set it up", blocks)
}

/// Another environment chosen in the open dialog: the incident choices are for production only.
/// Slack keeps what the person typed in the blocks that stay.
pub(super) async fn environment_changed(
    state: &AppState,
    install: &Install,
    user: &str,
    raw: &Value,
) -> AppResult<()> {
    let view = &raw["view"];
    let form: Form =
        serde_json::from_str(word(&view["private_metadata"]).ok_or(AppError::Forbidden)?)
            .map_err(|_| AppError::Forbidden)?;
    let Request::TelemetrySetUp { project, .. } = form.request else {
        return Err(AppError::Forbidden);
    };
    if form.user != user {
        return Err(AppError::Forbidden);
    }
    let grant = grant(state, install.id, user, project, form.connection).await?;
    if admin_refusal(state, &grant, project).await?.is_some() {
        return Err(AppError::Forbidden);
    }
    let project_name = project_name(state, grant.org_id, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let environment = word(&raw["actions"][0]["selected_option"]["value"]).unwrap_or_default();
    let new = incidents::blocks(state, &grant, &project_name, environment).await;
    let shown = view["blocks"].as_array().ok_or(AppError::Forbidden)?;
    let view_id = word(&view["id"]).ok_or(AppError::Forbidden)?;
    // No hash: a second change before this redraw must still win. A submit checks again.
    api::views_update(
        &install.token,
        view_id,
        dialog(form, incidents::swap(shown, new))?,
    )
    .await?;
    Ok(())
}

/// Why this member may not add an application here, naming who can; `None` for an admin.
pub(crate) async fn admin_refusal(
    state: &AppState,
    grant: &Grant,
    project: Uuid,
) -> AppResult<Option<String>> {
    let allowed = grant.project_id == project
        && state
            .authz
            .permissions(grant.actor_id, grant.org_id, project, &["manage_access"])
            .await?
            .allows("manage_access");
    if allowed {
        return Ok(None);
    }
    let admins = telemetry::admin_names(&state.pool, grant.org_id, project).await;
    Ok(Some(format!(
        "Only a project admin can set this up. {} can.",
        names(&admins)
    )))
}

fn link_notice(markdown: &str) -> Value {
    json!({"type":"modal","title":plain("Hamster"),"close":plain("Close"),
        "blocks":[{"type":"section","text":{"type":"mrkdwn","text":cut(markdown, 2900)}}]})
}

pub(super) fn fields(values: &Value) -> Fields {
    let name = word(&values["name"]["name"]["value"]).unwrap_or_default();
    if name.is_empty() {
        return Err(("name", "Enter the application's name."));
    }
    if name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(("name", "Use up to 128 characters on one line."));
    }
    // Signals skips a service whose name breaks this rule, so it would never open an incident.
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
    {
        return Err((
            "name",
            "Start with a letter or number. After that, use letters, numbers, dots, dashes, colons and underscores, with no spaces.",
        ));
    }
    let environment = selection(values, "environment").unwrap_or_default();
    if !telemetry::application::ENVIRONMENTS.contains(&environment) {
        return Err(("environment", "Choose an environment."));
    }
    let repository = selection(values, "repository");
    // The dialog has this field only when the project has a repository.
    if repository.is_none() && !values["repository"].is_null() {
        return Err(("repository", "Choose the repository your app runs from."));
    }
    Ok(json!({
        "name": name,
        "environment": environment,
        "repository": repository,
        "incidents": incidents::chosen(values, environment)?,
    }))
}

/// The setup a submitted form makes. Every version of Studio must build the same one, or a form
/// retried during a deploy adds a second application.
fn operation(install: Uuid, event_id: &str) -> String {
    format!("slack-telemetry:{install}:{event_id}")
}

/// Whether another form from the same card added an application or is adding one now. A form that
/// ended without an application does not count, so the card can be used again after a failure.
/// Finished forms are deleted after three days; by then their card has no buttons.
async fn card_taken(
    db: impl sqlx::PgExecutor<'_>,
    install: Uuid,
    event_id: &str,
    channel: &str,
    card: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_events e WHERE e.install_id=$1 AND e.event_id<>$2 \
             AND e.envelope#>>'{form,request,TelemetrySetUp,source,0}'=$3 \
             AND e.envelope#>>'{form,request,TelemetrySetUp,card}'=$4 \
             AND ((e.state IN ('queued','processing') AND e.envelope ? 'telemetryCard' \
                   AND NOT e.envelope ? 'receipt') \
               OR EXISTS(SELECT 1 FROM telemetry_setups s \
                   WHERE s.operation='slack-telemetry:'||e.install_id||':'||e.event_id)))",
    )
    .bind(install)
    .bind(event_id)
    .bind(channel)
    .bind(card)
    .fetch_one(db)
    .await?)
}

/// One edit of the card. A slow Slack counts as refused for now, so nobody waits on it.
async fn edit_card(
    install: &Install,
    channel: &str,
    card: &str,
    text: &str,
    blocks: Vec<Value>,
) -> api::Edit {
    let edit = api::edit_blocks(&install.token, channel, card, text, blocks);
    let edit = tokio::time::timeout(std::time::Duration::from_secs(5), edit)
        .await
        .unwrap_or(api::Edit::Later);
    if edit != api::Edit::Done {
        tracing::warn!(?edit, install = %install.id, "slack telemetry setup card not updated");
    }
    edit
}

/// Takes the card for this form and shows `line` in place of its buttons. False when another
/// form has it. The card as it was stays on the queued event, for [`settle`] to put back.
async fn take_card(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    (channel, card): (&str, &str),
    offered: &Value,
    line: &str,
) -> AppResult<bool> {
    let (text, blocks) = match reply_card(state, install, grant, channel, offered).await {
        Ok((text, blocks, _)) => (text, blocks),
        // Without its offer the card stays as it is; the setup goes on.
        Err(error) => {
            tracing::warn!(%error, install = %install.id, "slack telemetry setup card not read");
            (String::new(), vec![])
        }
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("telemetry-card:{channel}:{card}"))
        .execute(&mut *tx)
        .await?;
    if card_taken(&mut *tx, install.id, event_id, channel, card).await? {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE chat_events SET envelope=envelope||jsonb_build_object('telemetryCard',$3::jsonb) \
         WHERE install_id=$1 AND event_id=$2 AND NOT envelope ? 'telemetryCard'",
    )
    .bind(install.id)
    .bind(event_id)
    .bind(json!({"text": text, "blocks": blocks}))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if !blocks.is_empty() {
        let (text, blocks) = only_line(line);
        edit_card(install, channel, card, &text, blocks).await;
    }
    Ok(true)
}

/// The card once its form is sent: one quiet line. The offer may no longer be true, as when the
/// setup opened no thread.
fn only_line(line: &str) -> (String, Vec<Value>) {
    let block = json!({"type":"context","elements":[{"type":"mrkdwn","text":cut(line, 2900)}]});
    (line.to_owned(), vec![block])
}

/// The reply to send for a form whose receipt is saved, once its card shows how it ended. While
/// Slack refuses that edit this is an error, so the event is retried and the reply waits for the
/// card. On the last try, or when the card can't be edited, the reply no longer names a button
/// that is not there.
pub(crate) async fn finish(
    state: &AppState,
    install: &Install,
    event_id: &str,
    message: &str,
) -> AppResult<String> {
    match settle(state, install, event_id).await? {
        api::Edit::Done => return Ok(message.to_owned()),
        api::Edit::Never(_) => {}
        api::Edit::Later => {
            let last: bool = sqlx::query_scalar(
                "SELECT attempts>=$3 FROM chat_events WHERE install_id=$1 AND event_id=$2",
            )
            .bind(install.id)
            .bind(event_id)
            .bind(worker::MAX_ATTEMPTS)
            .fetch_one(&state.pool)
            .await?;
            if !last {
                return Err(AppError::Unavailable(
                    "Slack did not update the telemetry setup card.".into(),
                ));
            }
        }
    }
    Ok(message.replace(PRESS_AGAIN, "Ask me again"))
}

/// Shows on the card how its submitted form ended: who set up what, or the buttons again. `Done`
/// also for a form that did not take its card, and `Never` when another form has it by now.
pub(crate) async fn settle(
    state: &AppState,
    install: &Install,
    event_id: &str,
) -> AppResult<api::Edit> {
    let envelope: Option<Value> = sqlx::query_scalar(
        "SELECT envelope FROM chat_events WHERE install_id=$1 AND event_id=$2 AND envelope ? 'telemetryCard'",
    )
    .bind(install.id)
    .bind(event_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(envelope) = envelope else {
        return Ok(api::Edit::Done);
    };
    let form: Form =
        serde_json::from_value(envelope["form"].clone()).map_err(anyhow::Error::from)?;
    let Request::TelemetrySetUp {
        source: Some((channel, _)),
        card: Some(card),
        ..
    } = form.request
    else {
        return Ok(api::Edit::Done);
    };
    let offer = envelope["telemetryCard"]["text"]
        .as_str()
        .unwrap_or_default();
    let Some(blocks) = envelope["telemetryCard"]["blocks"]
        .as_array()
        .filter(|blocks| !blocks.is_empty())
    else {
        return Ok(api::Edit::Done);
    };
    let (text, blocks) = match setups::by_operation(state, &operation(install.id, event_id)).await?
    {
        Some(setup) => {
            let (url, label) = match setup.thread {
                Some(thread) => (
                    crate::chat::thread_list::thread_url_for_origin(state.config.origin(), thread),
                    "Open the thread",
                ),
                None => (
                    telemetry::telemetry_link(state, setup.project),
                    "Settings → Telemetry",
                ),
            };
            let line = format!(
                "Set up by <@{}>: {} ({}). <{url}|{label}>",
                form.user,
                crate::chat::slack::escaped(&setup.name),
                setup.environment,
            );
            only_line(&line)
        }
        // Someone used the card again meanwhile: it shows their setup.
        None if card_taken(&state.pool, install.id, event_id, &channel, &card).await? => {
            return Ok(api::Edit::Never("card used again".into()));
        }
        None => (offer.to_owned(), blocks.clone()),
    };
    match edit_card(install, &channel, &card, &text, blocks.clone()).await {
        api::Edit::Later => {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            Ok(edit_card(install, &channel, &card, &text, blocks).await)
        }
        edit => Ok(edit),
    }
}

/// Slack refuses a whole dialog for one option value over 150 characters, so a longer name is
/// sent as its hash.
fn option_value(full_name: &str) -> String {
    if full_name.chars().count() <= crate::chat::slack::SOURCE_VALUE_MAX {
        full_name.to_owned()
    } else {
        Uuid::new_v5(&Uuid::NAMESPACE_OID, full_name.as_bytes()).to_string()
    }
}

fn source_link(state: &AppState, project: Uuid) -> String {
    links::project_settings(state.config.origin(), project, ProjectSettingsPage::Source)
}

fn disconnected(state: &AppState, project: Uuid) -> String {
    format!(
        "That repository is no longer connected to this project. Connect it in [Settings → Project → Source]({}).",
        source_link(state, project)
    )
}

/// Adds the application as the linked member, after proving their Slack membership and their
/// `manage_access` again. Replies in the Slack thread the card was in.
#[allow(clippy::too_many_arguments)]
pub(super) async fn submit(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    source: Option<(String, String)>,
    card: Option<&str>,
    another: bool,
    fields: &Value,
) -> AppResult<bool> {
    let (org, project, actor) = (grant.org_id, grant.project_id, grant.actor_id);
    let (channel, thread_ts) = match source {
        Some(place) => place,
        None => return Ok(false),
    };
    let reply = |message: String| {
        let (channel, thread_ts) = (channel.clone(), thread_ts.clone());
        async move {
            save_receipt(state, install, event_id, &message, &channel, &thread_ts).await?;
            let message = finish(state, install, event_id, &message).await?;
            post_reply(state, install, event_id, &channel, &thread_ts, &message).await?;
            Ok::<bool, AppError>(true)
        }
    };
    // Rights can change while the dialog is open: check them again as the linked member.
    if let Some(refusal) = admin_refusal(state, grant, project).await? {
        return reply(refusal).await;
    }
    if !worker::slack_member_proven(state, install, grant).await? {
        return reply(format!(
            "Slack couldn't verify your workspace membership. Add the application in [Settings → Telemetry]({}).",
            telemetry::telemetry_link(state, project)
        ))
        .await;
    }
    let project_name = project_name(state, org, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let name = word(&fields["name"]).ok_or(AppError::Forbidden)?.to_owned();
    let environment = word(&fields["environment"])
        .ok_or(AppError::Forbidden)?
        .to_owned();
    let repositories = telemetry::connected_repositories(&state.pool, org, project).await?;
    let connected = !repositories.is_empty();
    let chosen = word(&fields["repository"]).map(|value| {
        repositories
            .into_iter()
            .find(|repo| option_value(&repo.full_name) == value)
    });
    let chosen = match chosen {
        Some(None) => {
            return reply(format!("{} {PRESS_AGAIN}.", disconnected(state, project))).await;
        }
        // Connected while the dialog was open. A retry of an added application goes on.
        None if connected
            && setups::by_operation(state, &operation(install.id, event_id))
                .await?
                .is_none() =>
        {
            return reply(format!(
                "{project_name} has a connected repository now, so {PRODUCT_NAME} added nothing. {PRESS_AGAIN} and choose the repository your app runs from."
            ))
            .await;
        }
        chosen => chosen.flatten(),
    };
    let repository = chosen.as_ref().map(|repo| repo.full_name.clone());
    let label = chosen.map(|repo| repo.label);
    if let Some(card) = card {
        let line = format!(
            "Setting up {} ({environment})...",
            crate::chat::slack::escaped(&name)
        );
        let mut offered = json!({"projectId": project, "repository": repository});
        if another {
            offered["another"] = json!(telemetry::ANOTHER);
            offered["newApplication"] = json!({"name": name, "environment": environment});
        }
        if !take_card(
            state,
            install,
            event_id,
            grant,
            (&channel, card),
            &offered,
            &line,
        )
        .await?
        {
            return reply(format!(
                "Someone already submitted the form from this card, so {PRODUCT_NAME} added nothing this time. To add another application, ask me again or use [Settings → Telemetry]({}).",
                telemetry::telemetry_link(state, project)
            ))
            .await;
        }
    }
    let (host, exports) = match &repository {
        Some(repo) => inspect(state, actor, org, project, repo).await,
        None => (None, None),
    };
    let github = is_github(state, org, project, repository.as_deref()).await;
    let host_page = host
        .as_ref()
        .zip(repository.as_deref())
        .and_then(|(host, repo)| host.page(repo, github));
    let added = setups::add(
        state,
        NewSetup {
            operation: operation(install.id, event_id),
            org,
            project,
            actor,
            name,
            environment,
            repository: repository.clone(),
            host: host.clone(),
            host_page,
            install: install.id,
            channel: channel.clone(),
            thread_ts: thread_ts.clone(),
        },
    )
    .await;
    let setup = match added {
        Ok(setup) => setup,
        Err(AppError::Conflict(message) | AppError::Unavailable(message)) => {
            tracing::warn!(%project, %message, "Slack telemetry setup not added");
            return reply(format!(
                "{PRODUCT_NAME} could not add the application: {message} {PRESS_AGAIN}, or add it in [Settings → Telemetry]({}).",
                telemetry::telemetry_link(state, project)
            ))
            .await;
        }
        Err(error) => return Err(error),
    };
    let origin = state.config.origin();
    let readable = label.as_deref().unwrap_or("this repository");
    let mut thread = match (&repository, setup.thread, exports) {
        (_, Some(thread), _) => Some(ThreadOutcome::Started(thread).markdown(origin, &setup.name)),
        (Some(_), None, Some(true)) => Some(already_exports(&setup.name, readable)),
        (Some(_), None, _) => Some(
            open_thread(state, grant, &setup, readable, event_id)
                .await
                .markdown(origin, &setup.name),
        ),
        (None, None, _) => None,
    };
    if let (Some(line), Some(_), None) = (&mut thread, &repository, exports) {
        line.push_str(&format!(
            " I could not check `{readable}` for OpenTelemetry code."
        ));
    }
    let direct = install.provider.private_conversation(&channel);
    let mut message = setup_reply(&ReplyFacts {
        project: &project_name,
        name: &setup.name,
        environment: &setup.environment,
        repository: repository.as_deref(),
        github,
        host: host.as_ref(),
        thread,
        key_link: &telemetry::telemetry_link(state, project),
        endpoint: &telemetry_endpoint(state),
        told: told::read_line(state, org, project, &setup, direct).await,
    });
    // The application is in place, so the hand-off comes last and cannot undo it.
    let chosen = serde_json::from_value(fields["incidents"].clone()).unwrap_or_default();
    if let Some(line) =
        incidents::apply(state, install, event_id, grant, chosen, &project_name).await
    {
        if direct {
            message = format!("{message}\n\n{line}");
        } else {
            incidents::keep(state, install, event_id, &line).await?;
        }
    }
    reply(message).await
}

/// Saves the reply on the queued event before it is sent, so a retry repeats the reply and
/// never adds a second application or thread.
pub(super) async fn save_receipt(
    state: &AppState,
    install: &Install,
    event_id: &str,
    message: &str,
    channel: &str,
    thread_ts: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_events SET envelope=envelope||jsonb_build_object('receipt',$3::text,\
         'receiptTarget',jsonb_build_object('channel',$4::text,'threadTs',$5::text)) \
         WHERE install_id=$1 AND event_id=$2",
    )
    .bind(install.id)
    .bind(event_id)
    .bind(message)
    .bind(channel)
    .bind(thread_ts)
    .execute(&state.pool)
    .await?;
    Ok(())
}

fn telemetry_endpoint(state: &AppState) -> String {
    telemetry::endpoints(state)
        .ok()
        .and_then(|e| e["endpoint"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{}/otlp", state.config.origin().trim_end_matches('/')))
}

async fn is_github(state: &AppState, org: Uuid, project: Uuid, repo: Option<&str>) -> bool {
    let Some(repo) = repo else { return false };
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_repositories WHERE org_id=$1 AND project_id=$2 AND full_name=$3)
           AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$2 AND selected)",
    )
    .bind(org)
    .bind(project)
    .bind(repo)
    .fetch_one(&state.pool)
    .await
    .unwrap_or(false)
}

/// Where the chosen repository deploys, and whether its code already exports telemetry. `None`
/// for both when the member may not read it or the read failed: a channel reads the reply, so
/// it never says which.
async fn inspect(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repo: &str,
) -> (Option<Host>, Option<bool>) {
    let files = async {
        if !may_read(state, actor, org, project, repo).await? {
            return Ok(None);
        }
        crate::vocabulary::inventory::repository_files(state, org, project, repo).await
    };
    let tree = match files.await {
        Ok(Some(tree)) => tree,
        Ok(None) => return (None, None),
        Err(error) => {
            tracing::warn!(%project, %repo, %error, "telemetry setup could not read the repository");
            return (None, None);
        }
    };
    // The tree can hold hundreds of megabytes.
    tokio::task::spawn_blocking(move || {
        (
            host::detect(&tree.files),
            Some(exporter::exists(&tree.files)),
        )
    })
    .await
    .unwrap_or_default()
}

/// Whether the member may read the repository's code. A project's admin may lack that right for
/// a repository moved from another project.
async fn may_read(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repo: &str,
) -> AppResult<bool> {
    let mut tx = state.pool.begin().await?;
    let mut readable = false;
    for binding in crate::source::project_selection(&mut tx, project, org).await? {
        if binding.full_name != repo {
            continue;
        }
        match crate::source::require_repository_access_in(
            state, &mut tx, actor, org, project, &binding, "git_read",
        )
        .await
        {
            Ok(()) => readable = true,
            Err(AppError::Forbidden | AppError::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(readable)
}

enum ThreadOutcome {
    Started(Uuid),
    /// The thread exists but its work did not start; the Markdown says why.
    NotStarted(Uuid, String),
    /// The setup's token was revoked, so no thread opens.
    Revoked,
    Failed,
}

impl ThreadOutcome {
    fn markdown(&self, origin: &str, name: &str) -> String {
        let link = |thread: &Uuid| {
            format!(
                "[Send {name} errors to {PRODUCT_NAME}]({})",
                crate::chat::thread_list::thread_url_for_origin(origin, *thread)
            )
        };
        match self {
            Self::Started(thread) => format!("Opened thread: {}.", link(thread)),
            Self::NotStarted(thread, why) => {
                format!(
                    "Opened thread: {}. Its work did not start: {why}",
                    link(thread)
                )
            }
            Self::Revoked => format!(
                "The token for **{}** was revoked, so I opened no thread.",
                crate::chat::slack::escaped(name)
            ),
            Self::Failed => format!(
                "{PRODUCT_NAME} could not open the thread that adds OpenTelemetry. Press Open a thread to try again."
            ),
        }
    }
}

/// Opens "Send <name> errors to Hamster" and starts its delivery, as a decision's cloud build
/// does, under the member's own rights.
async fn open_thread(
    state: &AppState,
    grant: &Grant,
    setup: &Setup,
    repo: &str,
    event_id: &str,
) -> ThreadOutcome {
    let (org, project) = (grant.org_id, grant.project_id);
    let title = format!("Send {} errors to {PRODUCT_NAME}", setup.name);
    // One thread per setup, whoever asks: two people can press the button at once, and a thread's
    // operation is per person.
    let created = async {
        let mut tx = state.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("telemetry-setup-thread:{}", setup.id))
            .execute(&mut *tx)
            .await?;
        // Another admin can revoke the token or open the thread while this press waits.
        if let Some(now) = setups::by_id(state, setup.id).await? {
            if now.revoked {
                return Ok(None);
            }
            if let Some(thread) = now.thread {
                return Ok(Some((thread, false)));
            }
        }
        let created = crate::workspace::create_thread_as(
            state,
            grant.actor_id,
            crate::workspace::CreateThread {
                org_id: org,
                project_id: Some(project),
                idea: title.clone(),
                operation_id: format!("telemetry-setup-thread:{}", setup.id),
                attachment_ids: vec![],
            },
        )
        .await?;
        let thread = id(&created["id"]).ok_or(AppError::NotFound)?;
        if let Err(error) = setups::set_thread(state, setup.id, thread).await {
            tracing::warn!(%error, "telemetry setup thread not recorded");
        }
        tx.commit().await?;
        Ok::<_, AppError>(Some((thread, true)))
    }
    .await;
    let thread = match created {
        Ok(Some((thread, true))) => thread,
        Ok(Some((thread, false))) => return ThreadOutcome::Started(thread),
        Ok(None) => return ThreadOutcome::Revoked,
        Err(error) => {
            tracing::warn!(%error, setup = %setup.id, "telemetry setup thread not opened");
            return ThreadOutcome::Failed;
        }
    };
    let origin = state.config.origin();
    match prototype_handoff::delivery_blocker(state, grant, org, project).await {
        Ok(Some(block)) => {
            return ThreadOutcome::NotStarted(thread, block.markdown(origin, project));
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, %thread, "telemetry setup delivery check failed");
            return ThreadOutcome::NotStarted(
                thread,
                "Hamster could not check delivery. Start it from the thread.".into(),
            );
        }
    }
    let scoped = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(org, project, grant.id)),
        ..state.clone()
    };
    let brief = thread_brief(&setup.name, repo);
    match crate::team_work::start_in_thread(
        &scoped,
        grant,
        thread,
        &format!("telemetry-setup:{event_id}"),
        &title,
        &brief,
        None,
    )
    .await
    {
        Ok(
            crate::team_work::ThreadStart::Started | crate::team_work::ThreadStart::AlreadyHasWork,
        ) => ThreadOutcome::Started(thread),
        Ok(crate::team_work::ThreadStart::MemberLacks(right)) => ThreadOutcome::NotStarted(
            thread,
            format!("starting work needs the {right} right in this project."),
        ),
        Err(error) => {
            tracing::warn!(%error, %thread, "telemetry setup delivery not started");
            ThreadOutcome::NotStarted(
                thread,
                "Hamster could not start it. Start it from the thread.".into(),
            )
        }
    }
}

/// What the reply says when the chosen repository already has export code. It names no file: the
/// channel's readers may not read the repository.
fn already_exports(name: &str, repo: &str) -> String {
    format!(
        "I found OpenTelemetry export code or settings in `{repo}`, so I opened no thread. \
         I can't tell from the code whether it sends the errors of {name}. \
         If the variables below are already set, replacing them moves that telemetry here."
    )
}

/// The delivery's brief. It names the variables, never a key.
pub(crate) fn thread_brief(name: &str, repo: &str) -> String {
    format!(
        "{} The result: the application `{name}` in `{repo}` sends its errors, traces and logs to {PRODUCT_NAME}. \
         Where nothing exists yet, use the standard OpenTelemetry SDK for the project's language and configure it only from the environment: \
         OTEL_EXPORTER_OTLP_ENDPOINT, OTEL_EXPORTER_OTLP_PROTOCOL, OTEL_EXPORTER_OTLP_HEADERS and OTEL_SERVICE_NAME. \
         Never put a key or token in code, configuration files, tests, logs or this thread. \
         Document the four variables where the project documents its configuration. {}",
        telemetry::CHECK_FIRST,
        telemetry::merge_order_ask()
    )
}

pub(crate) struct ReplyFacts<'a> {
    pub project: &'a str,
    pub name: &'a str,
    pub environment: &'a str,
    pub repository: Option<&'a str>,
    pub github: bool,
    pub host: Option<&'a Host>,
    pub thread: Option<String>,
    pub key_link: &'a str,
    pub endpoint: &'a str,
    /// Who hears about an incident ([`told::read_line`]).
    pub told: Option<String>,
}

/// The reply after Set it up: what was added, the thread, and where the variables go. It
/// holds the placeholder `<your token>`, never the token.
pub(crate) fn setup_reply(facts: &ReplyFacts) -> String {
    let mut lines = vec![format!(
        "Added *{}* ({}) to {}.{}",
        facts.name,
        facts.environment,
        crate::chat::media::escape(facts.project),
        facts
            .thread
            .as_ref()
            .map(|t| format!(" {t}"))
            .unwrap_or_default()
    )];
    let copy = format!(
        "[Copy your token]({}) in {PRODUCT_NAME}. Only you can see it, for 24 hours.",
        facts.key_link
    );
    let env = telemetry::env_block(
        &telemetry::env_lines(facts.endpoint)
            .into_iter()
            .map(|line| line.replace("<your app>", facts.name))
            .collect::<Vec<_>>(),
    );
    let page = facts
        .host
        .zip(facts.repository)
        .and_then(|(host, repo)| Some((host, host.page(repo, facts.github)?)));
    match page {
        Some((host, (label, url))) => {
            lines.push(format!(
                "{} deploys on {}. Two steps left:",
                facts.name,
                host.name()
            ));
            lines.push(format!("1. {copy}"));
            lines.push(format!("2. Set these in [{label}]({url}):"));
        }
        None => {
            lines.push("Two steps left:".into());
            lines.push(format!("1. {copy}"));
            lines.push("2. Set these where your app runs:".into());
        }
    }
    let told = facts.told.as_ref();
    let told = told.map(|line| format!("{line}\n\n")).unwrap_or_default();
    format!(
        "{}{env}{told}I'll reply here when the first batch arrives.",
        lines.join("\n")
    )
}

/// The clicked message with `line` in place of its Open a thread button.
fn without_thread_button(message: &Value, line: &str) -> (String, Vec<Value>) {
    let mut blocks = message["blocks"].as_array().cloned().unwrap_or_default();
    for block in &mut blocks {
        if let Some(elements) = block["elements"].as_array_mut() {
            elements.retain(|element| element["action_id"] != OPEN_THREAD);
        }
    }
    blocks.retain(|block| {
        block["type"] != "actions"
            || block["elements"]
                .as_array()
                .is_some_and(|elements| !elements.is_empty())
    });
    blocks.push(json!({"type":"markdown","text":line}));
    let text = word(&message["text"]).unwrap_or_default();
    (format!("{text}\n{line}"), blocks)
}

/// Posts the reply of a submitted form. While its setup has no thread, the reply offers one.
pub(crate) async fn post_reply(
    state: &AppState,
    install: &Install,
    event_id: &str,
    channel: &str,
    thread_ts: &str,
    message: &str,
) -> AppResult<()> {
    incidents::tell(state, install, event_id).await;
    let setup = setups::by_operation(state, &operation(install.id, event_id)).await?;
    let Some(setup) = setup.filter(Setup::offers_thread) else {
        return api::post(&install.token, channel, Some(thread_ts), message).await;
    };
    let blocks = vec![
        json!({"type":"markdown","text":message}),
        json!({"type":"actions","block_id":"telemetry_setup_thread","elements":[
            button("Open a thread", OPEN_THREAD, &setup.id.to_string())]}),
    ];
    api::post_in_thread(&install.token, channel, thread_ts, message, blocks).await
}

/// Not now, Check again, Open a thread and Revoke token. Each runs as the clicker's linked member.
pub(super) async fn act(
    state: &AppState,
    install: &Install,
    user: &str,
    action: &str,
    raw: &Value,
) -> AppResult<()> {
    let Some((channel, thread_ts)) = clicked_thread(raw) else {
        return Ok(());
    };
    let message_ts = word(&raw["message"]["ts"]).unwrap_or(&thread_ts).to_owned();
    let tell = |text: String| {
        let (channel, thread_ts) = (channel.clone(), thread_ts.clone());
        async move { api::post(&install.token, &channel, Some(&thread_ts), &text).await }
    };
    let person = match member(state, install.id, user, team_id(raw).unwrap_or_default()).await {
        Ok(person) => person,
        Err(AppError::Unauthorized) => return tell(LINK.into()).await,
        Err(error) => return Err(error),
    };
    if action == NOT_NOW {
        let project = id(&raw["actions"][0]["value"]).ok_or(AppError::Forbidden)?;
        let Ok(grant) = grant(state, install.id, user, project, person.connection).await else {
            return Ok(());
        };
        // The card is the admins' offer: anyone else is told privately and it stays.
        if admin_refusal(state, &grant, project).await?.is_some() {
            return api::post_private(
                &install.token,
                &channel,
                user,
                Some(&thread_ts),
                NOT_NOW_REFUSED,
            )
            .await;
        }
        // Someone submitted its form: the card shows that setup.
        if card_taken(&state.pool, install.id, "", &channel, &message_ts).await? {
            return Ok(());
        }
        let text = "Not now. Ask me again any time to set up error telemetry.";
        let blocks = vec![json!({"type":"context","elements":[{"type":"plain_text","text":text}]})];
        edit_card(install, &channel, &message_ts, text, blocks).await;
        return Ok(());
    }
    let setup_id = id(&raw["actions"][0]["value"]).ok_or(AppError::Forbidden)?;
    let Some(mut setup) = setups::by_id(state, setup_id).await? else {
        return Ok(());
    };
    let Ok(grant) = grant(state, install.id, user, setup.project, person.connection).await else {
        return tell(
            "You can't act on this project's telemetry. Check your access in Hamster.".into(),
        )
        .await;
    };
    if grant.org_id != setup.org {
        return Ok(());
    }
    if let Some(refusal) = admin_refusal(state, &grant, setup.project).await? {
        return tell(refusal).await;
    }
    if !worker::slack_member_proven(state, install, &grant).await? {
        return tell(format!(
            "Slack couldn't verify your workspace membership. Use [Settings → Telemetry]({}) instead.",
            telemetry::telemetry_link(state, setup.project)
        ))
        .await;
    }
    match action {
        // Slack mrkdwn, so Last received shows in the reader's own time zone.
        CHECK => watch::check(state, &install.token, &setup, &channel, &thread_ts).await,
        OPEN_THREAD => {
            let origin = state.config.origin();
            let outcome = if setup.revoked {
                ThreadOutcome::Revoked
            } else if let Some(thread) = setup.thread {
                ThreadOutcome::Started(thread)
            } else {
                let repositories =
                    telemetry::connected_repositories(&state.pool, setup.org, setup.project)
                        .await?;
                let Some(repo) = repositories
                    .into_iter()
                    .find(|repo| Some(&repo.full_name) == setup.repository.as_ref())
                else {
                    return tell(format!(
                        "{} I opened no thread.",
                        disconnected(state, setup.project)
                    ))
                    .await;
                };
                open_thread(state, &grant, &setup, &repo.label, &setup.id.to_string()).await
            };
            let line = outcome.markdown(origin, &setup.name);
            match outcome {
                ThreadOutcome::Started(thread) | ThreadOutcome::NotStarted(thread, _) => {
                    setup.thread = Some(thread);
                    // Starting the work takes a while. A token revoked meanwhile keeps its
                    // message without buttons.
                    if let Ok(Some(now)) = setups::by_id(state, setup.id).await {
                        setup.revoked = now.revoked;
                    }
                }
                ThreadOutcome::Revoked => setup.revoked = true,
                // The button stays: no thread exists.
                ThreadOutcome::Failed => return tell(line).await,
            }
            let (text, blocks) = if raw["actions"][0]["block_id"] != watch::BLOCK {
                without_thread_button(&raw["message"], &line)
            } else if setup.revoked {
                (line.clone(), vec![])
            } else {
                let link = telemetry::telemetry_link(state, setup.project);
                watch::with_thread(&setup, &link, &line)
            };
            match api::update_blocks(&install.token, &channel, &message_ts, &text, blocks).await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, setup = %setup.id, "telemetry setup message not updated");
                }
            }
            // The thread may exist by now, so the person hears of it either way.
            tell(line).await
        }
        REVOKE => {
            let operation = Uuid::new_v5(
                &Uuid::NAMESPACE_OID,
                format!("telemetry-setup-revoke:{}", setup.id).as_bytes(),
            );
            let link = telemetry::telemetry_link(state, setup.project);
            let text = match telemetry::revoke_credential(
                state,
                grant.actor_id,
                setup.org,
                setup.project,
                setup.credential,
                operation,
            )
            .await
            {
                Ok(_) => {
                    setups::mark_revoked(state, setup.id).await?;
                    format!(
                        "Revoked the token for *{}*. It no longer sends telemetry. [Settings → Telemetry]({link}) shows its applications.",
                        setup.name
                    )
                }
                Err(error) => {
                    tracing::warn!(%error, setup = %setup.id, "telemetry setup key not revoked");
                    // The buttons stay: the operation is fixed, so pressing again is safe.
                    return tell(format!(
                        "{PRODUCT_NAME} could not finish revoking the token. Press Revoke token again, or revoke it in [Settings → Telemetry]({link})."
                    ))
                    .await;
                }
            };
            api::update_blocks(&install.token, &channel, &message_ts, &text, vec![]).await?;
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
