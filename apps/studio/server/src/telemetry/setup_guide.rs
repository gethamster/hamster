//! One setup receipt for Chief, MCP `read signals`, `not_configured` recovery, and the
//! Telemetry page. It never carries a token: env lines use the placeholder `<your token>`.
use super::application::NewApplication;
use super::sending::{self, Application, Status};
use crate::{
    AppState,
    chat::incident_notice::{self, Told},
    error::AppResult,
    integrations::clients::Clients,
    system_mcp::links::{self, ProjectSettingsPage},
};
use serde_json::{Value, json};
use uuid::Uuid;

/// Seen on Vercel: the trace came 11 ms after the response, and the log 5 seconds later.
macro_rules! flush {
    () => {
        "On a serverless host such as Vercel, flush both traces and logs at the end of each request, because the host can pause the app before they are sent."
    };
}

const TOKEN_PLACEHOLDER: &str = "<your token>";
const APP_PLACEHOLDER: &str = "<your app>";
const NAMED_ADMINS: i64 = 3;
/// The guide's `another`: a new application was asked for in a project that has one already.
pub(crate) const ANOTHER: &str = "offer";
/// The guide's `another`: the application asked for is there already.
const ANOTHER_EXISTS: &str = "exists";

/// The six states that drive setup copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupState {
    NotConnected,
    PlatformSource,
    NoApplication,
    WaitingFirstBatch,
    Sending,
    Unreachable,
}

impl SetupState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotConnected => "not_connected",
            Self::PlatformSource => "platform_source",
            Self::NoApplication => "no_application",
            Self::WaitingFirstBatch => "waiting_first_batch",
            Self::Sending => "sending",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Facts the copy builder needs. Tests fill this without talking to Signals.
#[derive(Clone, Debug)]
pub(crate) struct GuideFacts {
    pub state: SetupState,
    /// Each live application, from [`sending::applications`].
    pub applications: Vec<Application>,
    pub project_name: String,
    pub link: String,
    pub signals_link: String,
    pub endpoint: String,
    pub grpc_endpoint: String,
    pub can_add: bool,
    /// Up to three admin names; empty when the audience cannot read or no admin has a name.
    pub who_can_add: Vec<String>,
    pub repository: RepositoryChoice,
    pub audience_can_read: bool,
    /// Who hears about a production incident now, when the audience can read the project.
    pub told: Told,
    /// Only the asker reads the answer, so it may name them.
    pub names_told: bool,
    /// The application the person asked to add.
    pub new_application: Option<NewApplication>,
}

impl GuideFacts {
    /// Only the application states take setup steps, env lines and a thread offer.
    fn actionable(&self) -> bool {
        self.audience_can_read
            && matches!(
                self.state,
                SetupState::NoApplication | SetupState::WaitingFirstBatch | SetupState::Sending
            )
    }

    /// The application asked for, when the project has one already: the person confirms it
    /// before any setup steps. The first application's setup stays as it is.
    fn another(&self) -> Option<&NewApplication> {
        self.new_application
            .as_ref()
            .filter(|_| self.actionable() && !self.applications.is_empty())
    }
}

/// Credentials a caller already read, so the guide does not read them again.
#[derive(Clone, Copy)]
pub(crate) enum KnownCredentials<'a> {
    Fetch,
    Read(&'a [Value]),
    Unreachable,
}

#[cfg(test)]
async fn setup_guide(
    state: &AppState,
    actor: Uuid,
    audience: &[Uuid],
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    setup_guide_with(
        state,
        actor,
        audience,
        org,
        project,
        KnownCredentials::Fetch,
        None,
        None,
        true,
    )
    .await
}

/// Build the setup guide for one actor and audience. A DM uses the asker alone. `credentials`
/// are what the caller already read, `named` the repository the person named, `new_application`
/// the application they asked to add. `only_asker` is
/// whether the asker alone is certain to read the answer: `audience` cannot tell, as it leaves
/// out people Hamster does not know.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn setup_guide_with(
    state: &AppState,
    actor: Uuid,
    audience: &[Uuid],
    org: Uuid,
    project: Uuid,
    credentials: KnownCredentials<'_>,
    named: Option<&str>,
    new_application: Option<&NewApplication>,
    only_asker: bool,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "read").await?;
    let audience_can_read = audience_reads_project(state, actor, audience, org, project).await?;
    // "You can add" speaks to the asker alone, so a shared audience gets the named admins.
    let asker_alone = audience.iter().all(|member| *member == actor);
    let can_manage = asker_alone
        && state
            .authz
            .permissions(actor, org, project, &["manage_access"])
            .await
            .map(|perms| perms.allows("manage_access"))
            .unwrap_or(false);
    let mut facts = gather(
        state,
        actor,
        org,
        project,
        audience_can_read,
        can_manage,
        credentials,
    )
    .await?;
    facts.names_told = only_asker && asker_alone;
    facts.new_application = new_application.cloned();
    if facts.actionable() {
        let repositories = connected_repositories(&state.pool, org, project).await?;
        facts.repository = RepositoryChoice::of(&repositories, named);
    }
    Ok(receipt(&facts))
}

/// Absolute Telemetry Settings URL for this project.
pub(crate) fn telemetry_link(state: &AppState, project: Uuid) -> String {
    links::project_settings(
        state.config.origin(),
        project,
        ProjectSettingsPage::Telemetry,
    )
}

/// `not_configured` recovery with an absolute Telemetry link.
pub(crate) fn not_configured_message(state: &AppState, project: Uuid) -> String {
    let link = telemetry_link(state, project);
    format!(
        "Signals is not set up for this project, so it has no telemetry or incidents. An installation administrator connects it. [Settings → Telemetry]({link}) shows the state."
    )
}

async fn audience_reads_project(
    state: &AppState,
    actor: Uuid,
    audience: &[Uuid],
    org: Uuid,
    project: Uuid,
) -> AppResult<bool> {
    let members: Vec<Uuid> = if audience.is_empty() {
        vec![actor]
    } else {
        audience.to_vec()
    };
    for member in members {
        if state
            .authz
            .check(member, org, project, "read")
            .await
            .is_err()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn gather(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    audience_can_read: bool,
    can_manage: bool,
    credentials: KnownCredentials<'_>,
) -> AppResult<GuideFacts> {
    let project_name: String =
        sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
            .bind(project)
            .bind(org)
            .fetch_optional(&state.pool)
            .await?
            .unwrap_or_else(|| "this project".into());
    let origin = state.config.origin();
    let link = links::project_settings(origin, project, ProjectSettingsPage::Telemetry);
    let signals_link = links::signals_incidents(origin, project);
    let endpoints = super::endpoints(state).unwrap_or_else(|_| {
        json!({"endpoint": format!("{}/otlp", origin.trim_end_matches('/')), "grpc_endpoint": origin})
    });
    let endpoint = endpoints["endpoint"].as_str().unwrap_or("").to_owned();
    let grpc_endpoint = endpoints["grpc_endpoint"].as_str().unwrap_or("").to_owned();
    let (setup_state, applications) = detect_state(state, actor, org, project, credentials).await;
    let mut facts = GuideFacts {
        state: setup_state,
        applications,
        project_name: if audience_can_read {
            project_name
        } else {
            "this project".into()
        },
        link,
        signals_link,
        endpoint,
        grpc_endpoint,
        can_add: false,
        who_can_add: vec![],
        repository: RepositoryChoice::None,
        audience_can_read,
        told: Told::default(),
        names_told: false,
        new_application: None,
    };
    if facts.actionable() {
        facts.can_add = can_manage;
        facts.who_can_add = admin_names(&state.pool, org, project).await;
        facts.told = incident_notice::told(&state.pool, org, project).await?;
    }
    Ok(facts)
}

/// The project's state and, when Signals answered, its live applications.
async fn detect_state(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    credentials: KnownCredentials<'_>,
) -> (SetupState, Vec<Application>) {
    let none = |state| (state, vec![]);
    let Ok((tenant, backend)) =
        crate::integrations::telemetry_scope(&state.pool, org, project).await
    else {
        return none(SetupState::NotConnected);
    };
    let Ok(clients) = Clients::configured(org) else {
        return none(SetupState::NotConnected);
    };
    let clients = clients.within_signals_project(project);
    if !matches!(clients.signals_read_enabled(&backend, &tenant), Ok(true)) {
        return none(SetupState::NotConnected);
    }
    match super::add_refusal(&clients, &backend, &tenant) {
        Ok(Some(_)) => return none(SetupState::PlatformSource),
        Ok(None) => {}
        Err(_) => return none(SetupState::Unreachable),
    }
    let fetched;
    let items = match credentials {
        KnownCredentials::Read(items) => items,
        KnownCredentials::Unreachable => return none(SetupState::Unreachable),
        KnownCredentials::Fetch => {
            match super::records(state, actor, org, project, Some("credentials")).await {
                Ok(items) => {
                    fetched = items;
                    &fetched
                }
                Err(_) => return none(SetupState::Unreachable),
            }
        }
    };
    let applications = sending::applications(items, chrono::Utc::now());
    (classify(&applications), applications)
}

/// The project's setup state. `Sending` means that some application sent a batch once; which one
/// sends now is in the applications themselves.
fn classify(applications: &[Application]) -> SetupState {
    if applications.is_empty() {
        SetupState::NoApplication
    } else if applications
        .iter()
        .all(|app| app.state == Status::NeverSent)
    {
        SetupState::WaitingFirstBatch
    } else {
        SetupState::Sending
    }
}

/// A connected repository: `full_name` addresses it, `label` is what people read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repository {
    pub full_name: String,
    pub label: String,
}

impl Repository {
    /// Our Git names repositories `<internal owner>/<name>`; people only know the name.
    /// GitHub keeps `owner/name`.
    pub(crate) fn new(full_name: String, our_git: bool) -> Self {
        let label = match full_name.rsplit_once('/') {
            Some((_, name)) if our_git && !name.is_empty() => name.to_owned(),
            _ => full_name.clone(),
        };
        Self { full_name, label }
    }
}

/// The repository a setup uses. Only the person can say which of several their app runs from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepositoryChoice {
    /// None is connected.
    None,
    /// The one the person named, or the only one.
    One(Repository),
    /// The person chooses: several are connected, and they named none, or a name several share.
    Several,
    /// The name they gave matches no connected repository, so they choose. Never a guess, even
    /// when only one is connected.
    Unmatched,
}

impl RepositoryChoice {
    /// By its full name, or else its short one.
    pub(crate) fn of(repositories: &[Repository], named: Option<&str>) -> Self {
        let named = named
            .map(|name| name.trim().trim_matches('`'))
            .filter(|name| !name.is_empty());
        let matches = |test: &dyn Fn(&Repository) -> bool| -> Vec<&Repository> {
            repositories.iter().filter(|repo| test(repo)).collect()
        };
        let found = match named {
            None => matches(&|_| true),
            Some(name) => {
                let full = matches(&|repo| repo.full_name.eq_ignore_ascii_case(name));
                if full.is_empty() {
                    matches(&|repo| {
                        repo.full_name
                            .rsplit('/')
                            .next()
                            .is_some_and(|short| short.eq_ignore_ascii_case(name))
                    })
                } else {
                    full
                }
            }
        };
        match found[..] {
            _ if repositories.is_empty() => Self::None,
            [] => Self::Unmatched,
            [repo] => Self::One(repo.clone()),
            _ => Self::Several,
        }
    }
}

/// Two repositories people would read as the same one show their full names.
fn distinct(mut repositories: Vec<Repository>) -> Vec<Repository> {
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for repo in &repositories {
        *seen.entry(repo.label.clone()).or_default() += 1;
    }
    for repo in &mut repositories {
        if seen[&repo.label] > 1 {
            repo.label.clone_from(&repo.full_name);
        }
    }
    repositories
}

/// Every repository connected to the project: the Set it up dialog's choices. A selected
/// Our Git repository leaves the GitHub links out, as `source::project_sources` does.
pub(crate) async fn connected_repositories(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<Repository>> {
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT full_name, our_git FROM (
           SELECT full_name, true AS our_git FROM our_git_repositories WHERE project_id=$1 AND selected
           UNION
           SELECT r.full_name, false FROM project_repositories r
           JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id
           WHERE r.project_id=$1 AND r.org_id=$2
             AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected)) repos
         ORDER BY full_name",
    )
    .bind(project)
    .bind(org)
    .fetch_all(pool)
    .await?;
    Ok(distinct(
        rows.into_iter()
            .map(|(full_name, our_git)| Repository::new(full_name, our_git))
            .collect(),
    ))
}

/// Named project admins only. A failed query is logged; the copy then says "A project admin".
pub(crate) async fn admin_names(pool: &sqlx::PgPool, org: Uuid, project: Uuid) -> Vec<String> {
    names_with(pool, org, project, &["manage_access"], NAMED_ADMINS).await
}

/// Named members who hold every one of `actions` on the project, at most `limit`.
pub(crate) async fn names_with(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    actions: &[&str],
    limit: i64,
) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT btrim(u.name) FROM users u
         JOIN memberships m ON m.user_id=u.id
         WHERE m.org_id=$1 AND m.active AND u.active AND NULLIF(btrim(u.name), '') IS NOT NULL
         AND authz_member_valid($1,u.id)
         AND (SELECT bool_and(authz_permission_valid($1,u.id,$2,action,false,ARRAY[]::uuid[])) FROM unnest($4::text[]) action)
         ORDER BY btrim(u.name),u.id LIMIT $3",
    )
    .bind(org)
    .bind(project)
    .bind(limit)
    .bind(actions)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%org, %project, %error, "telemetry setup guide could not read project admin names");
        vec![]
    })
}

/// Copyable env lines. Each is `KEY=value` only, so a client can write them to a `.env` file.
pub(crate) fn env_lines(endpoint: &str) -> Vec<String> {
    vec![
        format!("OTEL_EXPORTER_OTLP_ENDPOINT={endpoint}"),
        "OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf".into(),
        format!("OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20{TOKEN_PLACEHOLDER}"),
        format!("OTEL_SERVICE_NAME={APP_PLACEHOLDER}"),
    ]
}

/// The env lines as one copyable code block, with a blank line on each side. Not indented into
/// its numbered step: Slack drops a code block inside a list item, and keeps the numbering
/// around one outside it.
pub(crate) fn env_block(lines: &[String]) -> String {
    format!("\n\n```\n{}\n```\n\n", lines.join("\n"))
}

/// The answer when a card with its setup button follows it in Slack: the state, the button and
/// one link to do it by hand. The setup reply then gives the variables, once, with real values.
pub(crate) fn answer_above_card(guide: &Value, direct: bool) -> String {
    let by_hand = format!(
        "To do it by hand, open {}.",
        md_link(
            "Settings → Telemetry",
            // For another application, the page with its form open.
            guide["form"]
                .as_str()
                .or(guide["link"].as_str())
                .unwrap_or_default()
        )
    );
    // It asks the question, and the button under it is the yes.
    if guide["another"] == ANOTHER {
        let new: NewApplication =
            serde_json::from_value(guide["setUp"]["newApplication"].clone()).unwrap_or_default();
        if let Some(environment) = new.settings_environment() {
            return format!(
                "{}\n\nThe form in Slack does not have the {} environment. To use it, open {}, where the form is filled in.",
                guide["summary"].as_str().unwrap_or_default(),
                incident_notice::code(environment),
                md_link(
                    "Settings → Telemetry",
                    guide["form"].as_str().unwrap_or_default()
                ),
            );
        }
        return format!(
            "{}\n\n{by_hand}",
            guide["summary"].as_str().unwrap_or_default()
        );
    }
    let who = if direct {
        "Use"
    } else {
        "A project admin can use"
    };
    let choose = if guide["chooseRepository"] == true {
        " and choose the repository your app runs from"
    } else {
        ""
    };
    format!(
        "{}\n\nHamster can set it up from here. {who} the button below{choose}.\n\n{by_hand}",
        guide["summary"].as_str().unwrap_or_default(),
    )
}

/// The full answer of a guide whose own answer is short, from the same summary and steps: what
/// Slack gets when the card with the button does not reach it. `None` when it is not short, and
/// for another application: nobody gets the long guide before they confirm it.
pub(crate) fn full_answer_if_short(guide: &Value) -> Option<String> {
    if guide["another"].is_string() {
        return None;
    }
    let steps: Vec<String> = serde_json::from_value(guide["steps"].clone()).ok()?;
    let full = numbered(guide["summary"].as_str()?, &steps);
    (guide["answer"].as_str()? != full).then_some(full)
}

/// Takes the thread offer, or the question which repository it is for, out of a full guide. It
/// is always the last step.
pub(crate) fn drop_thread_offer(guide: &mut Value) {
    if guide["offerThread"] != true && guide["chooseRepository"] != true {
        return;
    }
    let mut steps: Vec<String> = serde_json::from_value(guide["steps"].clone()).unwrap_or_default();
    steps.pop();
    guide["answer"] = json!(numbered(
        guide["summary"].as_str().unwrap_or_default(),
        &steps
    ));
    guide["steps"] = json!(steps);
    guide["offerThread"] = json!(false);
    guide["threadBrief"] = Value::Null;
    guide["chooseRepository"] = json!(false);
}

/// The summary, three numbered steps, then the thread offer when there is one.
fn numbered(summary: &str, steps: &[String]) -> String {
    let mut answer = summary.to_owned();
    for (index, step) in steps.iter().enumerate() {
        answer.push_str(&match index {
            0 | 1 => format!("\n{}. {step}", index + 1),
            2 => format!("\n\n3. {step}"),
            _ => format!("\n\n{step}"),
        });
    }
    answer
}

/// The receipt carries setup values only in the states where they apply: `envLines`
/// and endpoints in the application states, `threadBrief` only with `offerThread`.
pub(crate) fn receipt(facts: &GuideFacts) -> Value {
    let another = facts.another();
    // The steps, variables and thread come with the setup, once the person confirms it.
    let actionable = facts.actionable() && another.is_none();
    let repository = match &facts.repository {
        RepositoryChoice::One(repo) if actionable => Some(repo.label.as_str()),
        _ => None,
    };
    let copy = copy_for(facts);
    let mut guide = json!({
        "state": facts.audience_can_read.then_some(facts.state.as_str()),
        "applications": facts.actionable()
            .then(|| facts.applications.iter().map(Application::json).collect::<Vec<_>>()),
        "productionState": facts.actionable().then(|| sending::production_state(&facts.applications)),
        "link": facts.link,
        "studioUrl": facts.link,
        "endpoint": actionable.then_some(&facts.endpoint),
        "grpcEndpoint": actionable.then_some(&facts.grpc_endpoint),
        "envLines": actionable.then(|| env_lines(&facts.endpoint)),
        "canAdd": facts.actionable() && facts.can_add,
        "whoCanAdd": if facts.actionable() { facts.who_can_add.clone() } else { vec![] },
        "offerThread": repository.is_some(),
        "threadBrief": repository.map(thread_brief),
        "chooseRepository": actionable
            && matches!(facts.repository, RepositoryChoice::Several | RepositoryChoice::Unmatched),
        "title": "Set up error telemetry",
        "summary": copy.summary,
        "steps": copy.steps,
        "answer": copy.answer,
        "permissionNote": copy.permission_note,
        "nextStep": {"action": copy.next_action, "studioUrl": facts.link},
    });
    if let Some(new) = another {
        if existing(facts, new).is_some() {
            guide["another"] = json!(ANOTHER_EXISTS);
        } else {
            guide["another"] = json!(ANOTHER);
            guide["form"] = json!(new.form_link(&facts.link));
        }
    }
    guide
}

fn existing<'a>(facts: &'a GuideFacts, new: &NewApplication) -> Option<&'a Application> {
    facts.applications.iter().find(|app| app.is(new))
}

struct Copy {
    summary: String,
    steps: Vec<String>,
    answer: String,
    permission_note: String,
    /// One linked sentence: what the reader does next.
    next_action: String,
}

impl Copy {
    /// A state whose whole answer is one linked sentence.
    fn single(text: String, permission_note: &str) -> Self {
        Self {
            summary: text.clone(),
            steps: vec![text.clone()],
            answer: text.clone(),
            permission_note: permission_note.into(),
            next_action: text,
        }
    }
}

fn md_link(label: &str, url: &str) -> String {
    format!("[{label}]({url})")
}

/// "Maya Lee", "Maya Lee or Riley Chen" or, with no named admin, "A project admin" (starts a sentence).
fn who_phrase(facts: &GuideFacts) -> String {
    match facts.who_can_add.split_last() {
        None => "A project admin".into(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

fn copy_for(facts: &GuideFacts) -> Copy {
    let telemetry = md_link("Settings → Telemetry", &facts.link);
    if !facts.audience_can_read {
        return Copy::single(
            format!(
                "Hamster takes standard OpenTelemetry (OTLP); you need no special library. Adding an application needs a project admin: {telemetry}."
            ),
            "Adding an application needs a project admin.",
        );
    }
    match facts.state {
        SetupState::NotConnected => Copy::single(
            format!(
                "Signals is not connected for {}. An installation administrator connects it. {telemetry} shows the state.",
                facts.project_name
            ),
            "An installation administrator connects Signals.",
        ),
        SetupState::PlatformSource => Copy::single(
            format!(
                "{} keeps its telemetry in a separate Signals, which your app cannot reach. To send telemetry from your own app, a project admin adds an application in another project. {telemetry} shows this project's state.",
                facts.project_name
            ),
            "An application added here could not send telemetry.",
        ),
        SetupState::Unreachable => Copy::single(
            format!(
                "I cannot reach Signals now. Try again in a few minutes. {telemetry} shows the state."
            ),
            "Signals did not answer.",
        ),
        SetupState::NoApplication | SetupState::WaitingFirstBatch | SetupState::Sending => {
            match facts.another() {
                Some(new) => another_copy(facts, new, &telemetry),
                None => application_copy(facts, &telemetry),
            }
        }
    }
}

/// The answer to a request for another application: what is connected now, then the question.
/// It is the whole answer where no button follows it, so there the link opens the filled form.
fn another_copy(facts: &GuideFacts, new: &NewApplication, telemetry: &str) -> Copy {
    if let Some(app) = existing(facts, new) {
        let other = if new.environment.is_none() {
            " To add it in another environment, tell me which one."
        } else {
            ""
        };
        return Copy::single(
            format!(
                "{} already has this application: {} See it in {telemetry}.{other}",
                facts.project_name,
                app.sentence()
            ),
            "This application is already there.",
        );
    }
    let status = sending::summary(&facts.project_name, &facts.applications, telemetry);
    let what = new.as_another();
    let summary = format!("{status}\n\nDo you want to add {what}?");
    let form = md_link("Settings → Telemetry", &new.form_link(&facts.link));
    let (answer, next_action) = if facts.can_add {
        let add = format!("Add it in {form}.");
        (format!("{summary} {add}"), add)
    } else {
        let ask = format!(
            "Adding {what} needs a project admin. {} can do it here: {form}.",
            who_phrase(facts)
        );
        (format!("{status}\n\n{ask}"), ask)
    };
    Copy {
        summary,
        steps: vec![],
        answer,
        permission_note: "Adding an application needs a project admin.".into(),
        next_action,
    }
}

fn application_copy(facts: &GuideFacts, telemetry: &str) -> Copy {
    let signals = md_link("Signals", &facts.signals_link);
    let env_block = env_block(&env_lines(&facts.endpoint));
    let permission_note = if facts.can_add {
        format!(
            "You can add an application in {telemetry}. It shows a token once. Copy it into your own secret store. Do not paste it here."
        )
    } else {
        format!(
            "Adding an application needs a project admin. {} can do it here: {telemetry}.",
            who_phrase(facts)
        )
    };
    let status = if facts.applications.is_empty() {
        format!(
            "{} has no application sending telemetry yet.",
            facts.project_name
        )
    } else {
        sending::summary(&facts.project_name, &facts.applications, telemetry)
    };
    let summary = format!(
        "{status} Hamster takes standard OpenTelemetry (OTLP); you need no special library."
    );
    let silent = |app: &Application| app.state == Status::NeverSent;
    let first_step = if facts.applications.iter().any(silent) {
        format!("Last received on {telemetry} confirms the first batch. Do not paste a token here.")
    } else if !facts.applications.is_empty() {
        format!("See Last received for each application on {telemetry}.")
    } else if facts.can_add {
        format!(
            "Add an application in {telemetry}. It shows a token once. Copy it into your own secret store. Do not paste it here."
        )
    } else {
        permission_note.clone()
    };
    let telemetry_page = md_link("Telemetry", &facts.link);
    let traces = md_link(
        "Traces",
        &facts
            .signals_link
            .replacen("&view=incidents&", "&view=traces&", 1),
    );
    let env_step = format!(
        "Set these where your app runs (for OTLP gRPC, use `{}` and protocol `grpc`):{env_block}{} After deploying, make one request, wait a minute, reload {telemetry_page} for Last received, then find the service or trace ID in {traces}. If Last received stays empty, check the endpoint, the protocol and the token in the exporter settings.",
        facts.grpc_endpoint,
        flush!()
    );
    let incident_step =
        incident_notice::guide_line(&facts.told, facts.names_told, telemetry, &signals);
    let mut steps = vec![first_step.clone(), env_step, incident_step];
    match &facts.repository {
        RepositoryChoice::One(repo) => steps.push(format!(
            "Want me to open a thread that adds OpenTelemetry to `{}`? It reads the endpoint and token from environment variables.",
            repo.label
        )),
        RepositoryChoice::Several => steps.push("This project has several repositories. Tell me which one your app runs from, and I can open a thread that adds OpenTelemetry to it.".into()),
        RepositoryChoice::Unmatched => steps.push("The name you gave matches no repository connected to this project. Tell me which connected repository your app runs from, and I can open a thread that adds OpenTelemetry to it.".into()),
        RepositoryChoice::None => {}
    }
    Copy {
        answer: numbered(&summary, &steps),
        summary,
        steps,
        permission_note,
        next_action: first_step,
    }
}

/// The line every telemetry thread's pull request carries, so reviewers know the merge order.
pub(crate) const MERGE_ORDER: &str =
    "Safe to merge before the key is set; telemetry starts once the OTEL_* variables are set.";

/// What a telemetry thread's brief asks for its pull request description.
pub(crate) fn merge_order_ask() -> String {
    format!("Put this line in the pull request description: \"{MERGE_ORDER}\"")
}

/// What every telemetry thread is told. A plain read of a repository can miss an exporter, and
/// two of them send everything twice.
pub(crate) const CHECK_FIRST: &str = concat!(
    "The repository may already have OpenTelemetry code. First check what exists and what it sends. Extend it, and never add a second exporter. ",
    flush!()
);

fn thread_brief(repo: &str) -> String {
    format!(
        "Add OpenTelemetry to {repo}. {CHECK_FIRST} Read the endpoint and token from environment variables. Never put a token in code, logs or the thread. {}",
        merge_order_ask()
    )
}

/// True when a JSON value has a `token` key at any depth.
pub(crate) fn contains_token_key(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.keys().any(|key| key.eq_ignore_ascii_case("token"))
                || map.values().any(contains_token_key)
        }
        Value::Array(items) => items.iter().any(contains_token_key),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://foundry.tryhamster.com/#settings/projects/00000000-0000-0000-0000-000000000001/telemetry";
    const ALL: [SetupState; 6] = [
        SetupState::NotConnected,
        SetupState::PlatformSource,
        SetupState::NoApplication,
        SetupState::WaitingFirstBatch,
        SetupState::Sending,
        SetupState::Unreachable,
    ];
    const ACTIONABLE: [SetupState; 3] = [
        SetupState::NoApplication,
        SetupState::WaitingFirstBatch,
        SetupState::Sending,
    ];

    fn applications(state: SetupState) -> Vec<Application> {
        let received = match state {
            SetupState::WaitingFirstBatch => json!(""),
            SetupState::Sending => json!(chrono::Utc::now()),
            _ => return vec![],
        };
        let item = json!({"name":"shop","environment":"production","last_received_at":received});
        sending::applications(&[item], chrono::Utc::now())
    }

    /// Facts as `gather` would build them. The receipt gates itself too, so tests
    /// also pass values `gather` would never combine.
    fn facts(state: SetupState, can_add: bool, audience: bool) -> GuideFacts {
        GuideFacts {
            state,
            applications: applications(state),
            project_name: "Foundry".into(),
            link: LINK.into(),
            signals_link: "https://foundry.tryhamster.com/#signals&view=incidents&project=00000000-0000-0000-0000-000000000001".into(),
            endpoint: "https://foundry.tryhamster.com/otlp".into(),
            grpc_endpoint: "https://foundry.tryhamster.com".into(),
            can_add,
            who_can_add: vec!["Maya Lee".into()],
            repository: RepositoryChoice::One(Repository::new("gethamster/foundry".into(), false)),
            audience_can_read: audience,
            told: Told::default(),
            names_told: false,
            new_application: None,
        }
    }

    fn asked(name: Option<&str>, environment: Option<&str>) -> Option<NewApplication> {
        let new = NewApplication {
            name: name.map(str::to_owned),
            environment: environment.map(str::to_owned),
        };
        Some(new.cleaned())
    }

    /// Noodler with `noodler` (production) sending, as its admin asked it in Slack.
    fn noodler(new_application: Option<NewApplication>, can_add: bool) -> GuideFacts {
        let mut facts = facts(SetupState::Sending, can_add, true);
        facts.project_name = "Noodler".into();
        facts.applications = sending::applications(
            &[
                json!({"name":"noodler","environment":"production","last_received_at":"2026-12-30T10:00:00Z"}),
            ],
            "2026-12-30T10:05:00Z".parse().unwrap(),
        );
        facts.new_application = new_application;
        facts
    }

    const NOODLER: &str =
        "`noodler` (production) is sending telemetry, last received 30 Dec 2026, 10:00 UTC.";

    #[test]
    fn another_application_is_confirmed_before_any_setup_steps() {
        let form = format!("{LINK}?add=noodler-cloudflare&environment=production");
        let new = || asked(Some(" `noodler-cloudflare` "), Some("prod"));
        let guide = receipt(&noodler(new(), true));
        let question =
            "Do you want to add `noodler-cloudflare` (production) as another application?";
        assert_eq!(
            guide["answer"],
            format!(
                "In Noodler, {NOODLER}\n\n{question} Add it in [Settings → Telemetry]({form})."
            )
        );
        // Above the card, the button is the yes.
        assert_eq!(
            answer_above_card(&guide, true),
            format!(
                "In Noodler, {NOODLER}\n\n{question}\n\nTo do it by hand, open [Settings → Telemetry]({form})."
            )
        );
        // Someone who cannot add it is told who can, not asked.
        let member = receipt(&noodler(new(), false));
        assert_eq!(
            member["answer"],
            format!(
                "In Noodler, {NOODLER}\n\nAdding `noodler-cloudflare` (production) as another application needs a project admin. Maya Lee can do it here: [Settings → Telemetry]({form})."
            )
        );
        for guide in [guide, member] {
            assert_eq!(guide["another"], ANOTHER);
            assert_eq!(guide["offerThread"], false);
            // No path leads from it to the long guide.
            assert_eq!(full_answer_if_short(&guide), None);
            let text = guide.to_string();
            assert!(!text.contains("OTEL_") && !text.contains("<your"), "{text}");
        }
    }

    #[test]
    fn what_the_person_left_out_is_not_made_up() {
        for (new, question) in [
            (
                asked(Some("jobs"), None),
                "add `jobs` as another application?",
            ),
            (
                asked(Some("jobs"), Some("QA")),
                "add `jobs` (qa) as another application?",
            ),
            (
                asked(None, Some("staging")),
                "add another application in staging?",
            ),
            (asked(Some(" "), None), "add another application?"),
        ] {
            let guide = receipt(&noodler(new, true));
            let answer = guide["answer"].as_str().unwrap();
            assert!(answer.contains(question), "{answer}");
        }
    }

    #[test]
    fn an_application_that_exists_is_linked_and_not_offered_again() {
        for (environment, more) in [
            (Some("production"), ""),
            (
                None,
                " To add it in another environment, tell me which one.",
            ),
        ] {
            let guide = receipt(&noodler(asked(Some("Noodler"), environment), true));
            assert_eq!(guide["another"], ANOTHER_EXISTS);
            assert_eq!(
                guide["answer"],
                format!(
                    "Noodler already has this application: {NOODLER} See it in [Settings → Telemetry]({LINK}).{more}"
                )
            );
        }
        let staging = receipt(&noodler(asked(Some("noodler"), Some("staging")), true));
        assert_eq!(staging["another"], ANOTHER);
        // The same name in an environment only Settings has is a new application too.
        let mut qa = receipt(&noodler(asked(Some("noodler"), Some("qa")), true));
        assert_eq!(qa["another"], ANOTHER);
        let form = format!("{LINK}?add=noodler&environment=qa");
        assert_eq!(qa["form"], form);
        assert_eq!(
            qa["answer"],
            format!(
                "In Noodler, {NOODLER}\n\nDo you want to add `noodler` (qa) as another application? Add it in [Settings → Telemetry]({form})."
            )
        );
        qa["setUp"] = json!({"newApplication": asked(Some("noodler"), Some("qa"))});
        assert_eq!(
            answer_above_card(&qa, true),
            format!(
                "In Noodler, {NOODLER}\n\nDo you want to add `noodler` (qa) as another application?\n\nThe form in Slack does not have the `qa` environment. To use it, open [Settings → Telemetry]({form}), where the form is filled in."
            )
        );
        // Once it is there, qa is a duplicate like any other.
        let mut both = noodler(asked(Some("noodler"), Some("qa")), true);
        both.applications = sending::applications(
            &[json!({"name":"noodler","environment":"QA","last_received_at":""})],
            chrono::Utc::now(),
        );
        assert_eq!(receipt(&both)["another"], ANOTHER_EXISTS);
    }

    #[test]
    fn a_requested_name_carries_no_mention_or_link() {
        let new = asked(Some("<!channel> & <https://e.example|jobs>"), None).unwrap();
        assert_eq!(new.name.as_deref(), Some("!channel https://e.example|jobs"));
        let guide = receipt(&noodler(asked(Some("<!channel>"), None), true));
        assert!(
            guide["answer"]
                .as_str()
                .unwrap()
                .contains("add `!channel` as")
        );
        assert!(!guide.to_string().contains("<!"), "{guide}");
    }

    #[test]
    fn a_plain_question_and_the_first_application_keep_the_guide() {
        let plain = receipt(&noodler(None, true));
        assert!(plain.get("another").is_none());
        let answer = plain["answer"].as_str().unwrap();
        assert!(
            answer.starts_with(&format!("In Noodler, {NOODLER} Hamster takes")),
            "{answer}"
        );
        assert!(answer.contains("OTEL_SERVICE_NAME=<your app>"), "{answer}");
        for (state, audience) in [
            (SetupState::NoApplication, true),
            (SetupState::Unreachable, true),
            (SetupState::NotConnected, true),
            // Readers outside the project never learn what it has.
            (SetupState::Sending, false),
        ] {
            let today = facts(state, true, audience);
            let mut new = today.clone();
            new.new_application = asked(Some("shop"), Some("production"));
            assert_eq!(receipt(&new), receipt(&today), "{state:?}");
        }
    }

    fn assert_common(guide: &Value) {
        assert_eq!(guide["link"], LINK);
        assert_eq!(guide["studioUrl"], LINK);
        assert_eq!(guide["nextStep"]["studioUrl"], LINK);
        assert!(!contains_token_key(guide), "{guide}");
        assert!(
            guide["nextStep"]["action"]
                .as_str()
                .unwrap()
                .contains(&format!("]({LINK})")),
            "{guide}"
        );
        assert!(
            guide["answer"]
                .as_str()
                .unwrap()
                .contains(&format!("]({LINK})")),
            "{guide}"
        );
    }

    #[test]
    fn non_actionable_states_carry_no_env_lines_or_thread_brief() {
        for state in [
            SetupState::NotConnected,
            SetupState::PlatformSource,
            SetupState::Unreachable,
        ] {
            for can_add in [true, false] {
                let guide = receipt(&facts(state, can_add, true));
                assert_common(&guide);
                assert_eq!(guide["state"], state.as_str());
                assert!(guide["envLines"].is_null(), "{state:?}");
                assert!(guide["endpoint"].is_null(), "{state:?}");
                assert!(guide["threadBrief"].is_null(), "{state:?}");
                assert_eq!(guide["offerThread"], false, "{state:?}");
                assert_eq!(guide["canAdd"], false, "{state:?}");
                assert_eq!(guide["whoCanAdd"], json!([]), "{state:?}");
                let text = guide.to_string();
                assert!(!text.contains("<your token>"), "{state:?}: {text}");
                assert!(!text.contains("OTEL_"), "{state:?}: {text}");
                assert!(!text.contains("gethamster/foundry"), "{state:?}: {text}");
                assert!(!text.contains("Want me to open a thread"), "{state:?}");
            }
        }
    }

    #[test]
    fn unreadable_audience_carries_no_env_lines_thread_or_names_in_any_state() {
        for state in ALL {
            let guide = receipt(&facts(state, true, false));
            assert_common(&guide);
            assert!(guide["state"].is_null());
            assert!(guide["envLines"].is_null());
            assert!(guide["threadBrief"].is_null());
            assert_eq!(guide["offerThread"], false);
            assert_eq!(guide["canAdd"], false);
            assert_eq!(guide["whoCanAdd"], json!([]));
            let text = guide.to_string();
            assert!(!text.contains("Maya Lee"), "{text}");
            assert!(!text.contains("Foundry"), "{text}");
            assert!(!text.contains("OTEL_"), "{text}");
            assert!(
                guide["answer"]
                    .as_str()
                    .unwrap()
                    .contains("Adding an application needs a project admin")
            );
        }
    }

    #[test]
    fn actionable_states_carry_env_lines_and_thread_only_when_offered() {
        for state in ACTIONABLE {
            for can_add in [true, false] {
                let guide = receipt(&facts(state, can_add, true));
                assert_common(&guide);
                assert_eq!(guide["state"], state.as_str());
                assert_eq!(guide["canAdd"], can_add);
                assert_eq!(guide["whoCanAdd"], json!(["Maya Lee"]));
                let lines = guide["envLines"].as_array().unwrap();
                assert_eq!(
                    lines[0],
                    "OTEL_EXPORTER_OTLP_ENDPOINT=https://foundry.tryhamster.com/otlp"
                );
                assert!(
                    lines
                        .iter()
                        .any(|line| line.as_str().unwrap().contains("<your token>"))
                );
                assert_eq!(guide["offerThread"], true);
                assert!(
                    guide["threadBrief"]
                        .as_str()
                        .unwrap()
                        .contains("gethamster/foundry")
                );
                assert!(
                    guide["threadBrief"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("\"{}\"", super::MERGE_ORDER))
                );
                let mut no_offer = facts(state, can_add, true);
                no_offer.repository = RepositoryChoice::None;
                let guide = receipt(&no_offer);
                assert!(guide["threadBrief"].is_null());
                assert!(
                    !guide["answer"]
                        .as_str()
                        .unwrap()
                        .contains("Want me to open a thread")
                );
            }
        }
    }

    #[test]
    fn a_named_repository_is_used_only_when_it_matches_one() {
        let ours = |name: &str| Repository::new(name.into(), true);
        let github = |name: &str| Repository::new(name.into(), false);
        let all = distinct(vec![
            ours("team-1/shop"),
            ours("team-1/api"),
            github("acme/web"),
            github("other/web"),
            github("acme/API"),
        ]);
        let chosen = |named: Option<&str>| match RepositoryChoice::of(&all, named) {
            RepositoryChoice::One(repo) => Some(repo.full_name),
            _ => None,
        };
        assert_eq!(chosen(Some(" `Shop` ")).as_deref(), Some("team-1/shop"));
        assert_eq!(chosen(Some("other/web")).as_deref(), Some("other/web"));
        for (ask, choice) in [
            (None, RepositoryChoice::Several),
            (Some(""), RepositoryChoice::Several),
            (Some("web"), RepositoryChoice::Several),
            (Some("api"), RepositoryChoice::Several),
            (Some("sho"), RepositoryChoice::Unmatched),
        ] {
            assert_eq!(RepositoryChoice::of(&all, ask), choice, "{ask:?}");
        }
        // The only repository is used without a name, never in place of another name.
        assert_eq!(
            RepositoryChoice::of(&all[..1], None),
            RepositoryChoice::One(all[0].clone())
        );
        assert_eq!(
            RepositoryChoice::of(&all[..1], Some("gone")),
            RepositoryChoice::Unmatched
        );
        assert_eq!(
            RepositoryChoice::of(&[], Some("shop")),
            RepositoryChoice::None
        );
        let same = distinct(vec![ours("team-1/shop"), ours("team-2/shop")]);
        assert_eq!(
            [&same[0].label, &same[1].label],
            ["team-1/shop", "team-2/shop"]
        );
        assert_eq!(all[0].label, "shop");
    }

    #[test]
    fn several_repositories_offer_no_thread_until_the_person_chooses() {
        for state in ACTIONABLE {
            for choice in [RepositoryChoice::Several, RepositoryChoice::Unmatched] {
                let mut asks = facts(state, true, true);
                asks.repository = choice;
                let mut guide = receipt(&asks);
                assert_eq!(guide["chooseRepository"], true);
                assert_eq!(guide["offerThread"], false);
                assert!(guide["threadBrief"].is_null());
                assert_eq!(guide["steps"].as_array().unwrap().len(), 4);
                drop_thread_offer(&mut guide);
                assert_eq!(guide["steps"].as_array().unwrap().len(), 3);
            }
        }
    }

    /// Seen on Vercel: the trace came 11 ms after the response, and the log 5 seconds later.
    #[test]
    fn a_coding_agent_is_told_to_flush_traces_and_logs_on_a_serverless_host() {
        let flush = "On a serverless host such as Vercel, flush both traces and logs at the end of each request";
        for state in ACTIONABLE {
            let guide = receipt(&facts(state, true, true));
            for field in ["answer", "threadBrief"] {
                let text = guide[field].as_str().unwrap();
                assert_eq!(text.matches(flush).count(), 1, "{state:?} {field}: {text}");
            }
        }
        // The brief of a thread that Set it up opens.
        let brief = crate::chat::slack::views::telemetry_setup::thread_brief("shop", "shop");
        assert_eq!(brief.matches(flush).count(), 1, "{brief}");
    }

    #[test]
    fn no_application_admin_copy_matches_the_plan() {
        let guide = receipt(&facts(SetupState::NoApplication, true, true));
        let answer = guide["answer"].as_str().unwrap();
        assert!(answer.contains("Foundry has no application sending telemetry yet"));
        assert!(answer.contains("standard OpenTelemetry (OTLP)"));
        assert!(answer.contains("you need no special library"));
        let blocks = crate::chat::slack::ask_reply_blocks(answer, &[], None, None, None).unwrap();
        let slack = blocks[0]["text"].as_str().unwrap();
        assert_eq!(blocks[0]["type"], "markdown");
        let traces = "https://foundry.tryhamster.com/#signals&view=traces&project=00000000-0000-0000-0000-000000000001";
        let check = format!(
            "On a serverless host such as Vercel, flush both traces and logs at the end of each request, because the host can pause the app before they are sent. After deploying, make one request, wait a minute, reload [Telemetry]({LINK}) for Last received, then find the service or trace ID in [Traces]({traces}). If Last received stays empty, check the endpoint, the protocol and the token in the exporter settings."
        );
        for text in [answer, slack] {
            assert!(text.contains(&format!(
                "\n\n```\nOTEL_EXPORTER_OTLP_ENDPOINT=https://foundry.tryhamster.com/otlp\nOTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf\nOTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>\nOTEL_SERVICE_NAME=<your app>\n```\n\n{check}\n\n3. "
            )));
        }
        assert!(answer.contains(&format!(
            "Add an application in [Settings → Telemetry]({LINK})"
        )));
        assert!(answer.contains("Do not paste it here"));
        assert!(answer.contains("OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>"));
        assert!(answer.contains("[Signals](https://foundry.tryhamster.com/#signals&view=incidents&project=00000000-0000-0000-0000-000000000001)"));
        assert!(
            answer.contains(
                "Want me to open a thread that adds OpenTelemetry to `gethamster/foundry`?"
            )
        );
        assert!(!answer.to_ascii_lowercase().contains("sdk"));
    }

    #[test]
    fn no_application_non_admin_names_who_can_add() {
        let guide = receipt(&facts(SetupState::NoApplication, false, true));
        let answer = guide["answer"].as_str().unwrap();
        assert!(
            answer
                .contains("Adding an application needs a project admin. Maya Lee can do it here:")
        );
        assert!(!answer.contains("Add an application in"));
        assert!(
            guide["nextStep"]["action"]
                .as_str()
                .unwrap()
                .contains("Maya Lee can do it here")
        );
    }

    #[test]
    fn no_named_admin_starts_the_sentence_with_a_capital() {
        let mut nameless = facts(SetupState::NoApplication, false, true);
        nameless.who_can_add = vec![];
        let guide = receipt(&nameless);
        assert!(guide["answer"].as_str().unwrap().contains(
            "Adding an application needs a project admin. A project admin can do it here:"
        ));
        assert_eq!(guide["whoCanAdd"], json!([]));
        nameless.who_can_add = vec!["Maya Lee".into(), "Riley Chen".into(), "Sam Ito".into()];
        assert!(
            receipt(&nameless)["answer"]
                .as_str()
                .unwrap()
                .contains("Maya Lee, Riley Chen or Sam Ito can do it here:")
        );
    }

    #[test]
    fn not_connected_platform_and_unreachable_copy() {
        let not_connected = receipt(&facts(SetupState::NotConnected, false, true));
        let answer = not_connected["answer"].as_str().unwrap();
        assert!(answer.contains("Signals is not connected for Foundry"));
        assert!(answer.contains(&format!("[Settings → Telemetry]({LINK}) shows the state.")));
        let platform = receipt(&facts(SetupState::PlatformSource, false, true));
        let answer = platform["answer"].as_str().unwrap();
        assert!(answer.contains("separate Signals"));
        assert!(!answer.contains("Add one"));
        assert!(answer.contains("a project admin adds an application in another project"));
        let unreachable = receipt(&facts(SetupState::Unreachable, false, true));
        assert!(
            unreachable["answer"]
                .as_str()
                .unwrap()
                .starts_with("I cannot reach Signals now. Try again in a few minutes.")
        );
    }

    /// The project's state keeps its meaning for the agents that read it: `sending` once any
    /// application sent a batch.
    #[test]
    fn the_project_state_keeps_its_meaning() {
        let state = |items: &[Value]| classify(&sending::applications(items, chrono::Utc::now()));
        assert_eq!(state(&[]), SetupState::NoApplication);
        assert_eq!(
            state(&[json!({"revoked_at":"2026-01-01T00:00:00Z"})]),
            SetupState::NoApplication
        );
        assert_eq!(state(&[json!({"id":"one"})]), SetupState::WaitingFirstBatch);
        assert_eq!(
            state(&[json!({"id":"one","last_received_at":"2026-01-01T00:00:00Z"})]),
            SetupState::Sending
        );
    }

    /// The fault: a development application that sent data hid the silent production one.
    #[test]
    fn a_silent_production_application_is_said_first() {
        let now: chrono::DateTime<chrono::Utc> = "2026-12-23T15:00:00Z".parse().unwrap();
        let mut facts = facts(SetupState::Sending, true, true);
        facts.project_name = "System".into();
        facts.applications = sending::applications(
            &[
                json!({"name":"system-dev","environment":"development","revoked_at":"","last_received_at":"2026-12-23T14:02:00.5Z"}),
                json!({"name":"foundry","environment":"production","revoked_at":"","last_received_at":""}),
            ],
            now,
        );
        let guide = receipt(&facts);
        for text in [&guide["summary"], &guide["answer"]] {
            let text = text.as_str().unwrap();
            assert!(text.starts_with("In System, `foundry` (production) has not sent any telemetry yet, so Hamster cannot open production incidents for it. `system-dev` (development) is sending telemetry, last received 23 Dec 2026, 14:02 UTC. "), "{text}");
        }
        assert_eq!(guide["state"], "sending");
        assert_eq!(guide["productionState"], "never_sent");
        assert_eq!(
            guide["applications"],
            json!([
                {"name":"foundry","environment":"production","state":"never_sent","lastReceivedAt":null},
                {"name":"system-dev","environment":"development","state":"sending","lastReceivedAt":"2026-12-23T14:02:00.500Z"},
            ])
        );
        facts.audience_can_read = false;
        let hidden = receipt(&facts);
        assert!(hidden["applications"].is_null() && hidden["productionState"].is_null());
        assert!(!hidden.to_string().contains("foundry`"), "{hidden}");
    }

    #[test]
    fn people_read_the_repository_name_not_the_internal_our_git_owner() {
        let our_git = super::Repository::new(
            "system-3e1c36fab2d44af7bef1ea51b3d21cf5/card-check".into(),
            true,
        );
        assert_eq!(our_git.label, "card-check");
        assert_eq!(
            our_git.full_name,
            "system-3e1c36fab2d44af7bef1ea51b3d21cf5/card-check"
        );
        let github = super::Repository::new("acme/card-check".into(), false);
        assert_eq!(github.label, "acme/card-check");
    }
}

#[cfg(test)]
mod postgres_tests {
    use super::*;
    use crate::AppState;
    use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
    use serde_json::json;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Clone, Default)]
    struct Fixture {
        items: Arc<Mutex<Vec<Value>>>,
        down: Arc<AtomicBool>,
    }

    async fn credentials(State(fixture): State<Fixture>) -> (StatusCode, Json<Value>) {
        if fixture.down.load(Ordering::SeqCst) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error":"down"})),
            );
        }
        (
            StatusCode::OK,
            Json(json!({"items": fixture.items.lock().unwrap().clone()})),
        )
    }

    async fn sources(State(fixture): State<Fixture>) -> (StatusCode, Json<Value>) {
        if fixture.down.load(Ordering::SeqCst) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error":"down"})),
            );
        }
        (StatusCode::OK, Json(json!({"items": []})))
    }

    /// Keys only one surface carries: Chief's topic wrapper, and the MCP receipt's source list.
    const CHIEF_ONLY: [&str; 5] = ["topic", "availableTopics", "title", "studioUrl", "setUp"];
    const MCP_ONLY: [&str; 5] = ["configured", "sources", "types", "items", "scopes"];

    fn urls(text: &str, open: &str, close: char) -> std::collections::BTreeSet<String> {
        text.split(open)
            .skip(1)
            .filter_map(|rest| rest.split(close).next())
            .map(str::to_owned)
            .collect()
    }

    /// The Slack answer (Chief's `workspace_setup_help`) and the MCP `read signals` answer
    /// for one asker carry the same facts and links; only one-surface keys may differ.
    ///
    /// One difference is on purpose: when a card with a setup button follows the Slack answer,
    /// that answer is short, because the setup reply gives the variables with real values.
    /// MCP has no card, so its answer stays full. Every other key is still the same.
    async fn assert_parity(
        state: &AppState,
        org: Uuid,
        project: Uuid,
        actor: Uuid,
    ) -> anyhow::Result<Value> {
        use crate::chat::slack::views::telemetry_setup::Asker;
        let chief = crate::intelligence::workspace::setup_help::telemetry_help(
            state,
            actor,
            &[actor],
            org,
            project,
            false,
            None,
            None,
            None,
            true,
        )
        .await?;
        let grant = crate::agent_access::Grant {
            id: Uuid::new_v4(),
            actor_id: actor,
            org_id: org,
            project_id: project,
            client_id: "parity".into(),
        };
        let mcp = crate::system_mcp::signals::sources(state, &grant, None).await?;
        let (Value::Object(a), Value::Object(b)) = (&chief, &mcp) else {
            anyhow::bail!("both surfaces answer with an object");
        };
        let shared = a
            .keys()
            .chain(b.keys())
            .filter(|key| !CHIEF_ONLY.contains(&key.as_str()) && !MCP_ONLY.contains(&key.as_str()));
        for key in shared {
            assert_eq!(
                a.get(key),
                b.get(key),
                "{key} differs for state {}",
                chief["state"]
            );
        }
        let answer = chief["answer"].as_str().unwrap_or_default();
        let slack = crate::chat::slack::markdown::gfm_to_slack_mrkdwn(answer);
        let slack_urls: std::collections::BTreeSet<String> = urls(&slack, "<", '>')
            .into_iter()
            .filter_map(|link| link.split('|').next().map(str::to_owned))
            .filter(|url| url.starts_with("http"))
            .collect();
        let mcp_urls = urls(mcp["answer"].as_str().unwrap_or_default(), "](", ')');
        assert!(!mcp_urls.is_empty(), "{mcp}");
        assert_eq!(
            slack_urls, mcp_urls,
            "links differ for state {}",
            chief["state"]
        );
        for (direct, is_admin, keeps_tokens) in [
            (true, true, true),
            (true, false, true),
            (false, true, true),
            (false, false, true),
            (true, true, false),
            (false, true, false),
        ] {
            let asker = Asker {
                direct,
                is_admin,
                keeps_tokens,
            };
            let mut slack = crate::intelligence::workspace::setup_help::telemetry_help(
                state,
                actor,
                &[actor],
                org,
                project,
                false,
                Some(asker),
                None,
                None,
                true,
            )
            .await?;
            // `setUp` decides whether there is a card at all, `sees_set_up` whether it has the
            // button. The answer is short only with both, and only before the first application.
            let short = chief["state"] == "no_application" && keeps_tokens && (!direct || is_admin);
            assert_eq!(slack["answer"] != chief["answer"], short);
            // Only a guide that offered the setup can lose its card, so only that one is rebuilt.
            if slack["setUp"].is_object() {
                assert_eq!(
                    full_answer_if_short(&slack),
                    short.then(|| chief["answer"].as_str().unwrap_or_default().to_owned()),
                    "the full guide is there when no button reaches Slack"
                );
            }
            if short {
                let answer = slack["answer"].as_str().unwrap_or_default();
                assert!(
                    answer.contains("Hamster can set it up from here."),
                    "{answer}"
                );
                assert!(!answer.contains("OTEL_"), "{answer}");
                assert_eq!(
                    urls(answer, "](", ')'),
                    [expected_link(project)].into(),
                    "the way to do it by hand stays"
                );
                slack["answer"] = chief["answer"].clone();
            }
            assert_eq!(slack, chief, "only the answer is shorter");
        }
        // A guessed project has no card, so even an admin gets the full guide.
        let guessed = crate::intelligence::workspace::setup_help::telemetry_help(
            state,
            actor,
            &[actor],
            org,
            project,
            true,
            Some(Asker {
                direct: true,
                is_admin: true,
                keeps_tokens: true,
            }),
            None,
            None,
            true,
        )
        .await?;
        assert!(guessed["setUp"].is_null());
        // The same guide, but it offers no work for a project nobody named.
        let mut named = chief.clone();
        drop_thread_offer(&mut named);
        let answer = guessed["answer"].as_str().unwrap_or_default();
        assert!(answer.starts_with(named["answer"].as_str().unwrap_or("no answer")));
        assert!(!answer.contains("Want me to"), "{answer}");
        assert!(!answer.contains("Tell me which"), "{answer}");
        Ok(chief)
    }

    /// The setup answer names the people an incident reaches, and its private channel, only
    /// where the asker alone reads it. In a Slack channel, and wherever that is not certain, it
    /// gives a count. `context.audience` is the asker alone in every case: a channel with one
    /// linked member looks like that too, so it cannot decide.
    async fn assert_names_only_in_a_private_answer(
        state: &AppState,
        org: Uuid,
        project: Uuid,
        admin: Uuid,
        member: Uuid,
    ) -> anyhow::Result<()> {
        const NAMED: &str = "I will DM Riley Chen and post in #secret-ops.";
        const COUNTED: &str =
            "I will send a direct message to 1 person and post in the project's incident channel.";
        // Services with their own alerts follow the same rule.
        const OWN_NAMED: &str = "for `billing` I will DM Riley Chen and post in #secret-ops; for `jobs` I will DM Riley Chen.";
        const OWN_COUNTED: &str = "for `billing` I will send a direct message to 1 person and post in the project's incident channel; for `jobs` I will send a direct message to 1 person.";
        let pool = &state.pool;
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
            .bind(install).bind(org).bind(project).execute(pool).await?;
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',$1::text,now()+interval '1 hour')")
            .bind(connection).bind(member).bind(org).bind(project).execute(pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'URILEY',$3,$4)")
            .bind(Uuid::new_v4()).bind(install).bind(member).bind(connection).execute(pool).await?;
        sqlx::query("INSERT INTO telemetry_applications(credential_id,project_id,environment,created_by) VALUES($1,$2,'production',$3)")
            .bind(Uuid::new_v4()).bind(project).bind(member).execute(pool).await?;
        sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C7','secret-ops')")
            .bind(install).bind(project).execute(pool).await?;
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,routes) VALUES($1,$2)")
            .bind(project)
            .bind(json!([
                {"service": "billing", "people": [member], "channel": true},
                {"service": "jobs", "people": [member], "channel": false},
            ]))
            .execute(pool)
            .await?;

        // (case, where the latest message came from, what else is on record, names shown)
        for (case, place, record, named) in [
            ("a direct message", Some("direct"), "", true),
            ("a web chat of one person", None, "", true),
            ("a channel", Some("channel"), "", false),
            ("the sync channel", Some("sync"), "", false),
            (
                "typed in Hamster, answered in the channel too",
                Some("hamster"),
                "",
                false,
            ),
            (
                "a place this code does not know",
                Some("elsewhere"),
                "",
                false,
            ),
            (
                "a channel thread continued elsewhere",
                None,
                "origin",
                false,
            ),
            (
                "a channel ask with no origin on record",
                None,
                "audience",
                false,
            ),
            ("a chat with an added reader", None, "reader", false),
            (
                "a message in another person's chat",
                Some("direct"),
                "starter",
                false,
            ),
            ("no conversation", None, "none", false),
        ] {
            let id = Uuid::new_v4();
            let creator = if record == "starter" { member } else { admin };
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$2,$3,'conversation',true,$4)")
                .bind(id).bind(org).bind(project).bind(creator).execute(pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$1::text)")
                .bind(id).bind(org).bind(project).bind(creator).execute(pool).await?;
            let chat = place.map_or(json!({}), |place| json!({"chat":{"place":place}}));
            sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$2::text,'agent_message','h',$4,'complete')")
                .bind(org).bind(id).bind(admin).bind(chat).execute(pool).await?;
            match record {
                "origin" => {
                    sqlx::query("INSERT INTO chat_ask_origins(agent_conversation_id,install_id,conversation_id,thread_id,continued_elsewhere_at) VALUES($1,$2,'C1','1.1',now())")
                        .bind(id).bind(install).execute(pool).await?;
                }
                "audience" => {
                    sqlx::query("INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience) VALUES($1,$2,$3,ARRAY[$2])")
                        .bind(org).bind(admin).bind(id.to_string()).execute(pool).await?;
                }
                "reader" => {
                    sqlx::query("INSERT INTO agent_conversation_readers(conversation_id,member_id,org_id,added_by) VALUES($1,$2,$3,$4)")
                        .bind(id).bind(member).bind(org).bind(admin).execute(pool).await?;
                }
                _ => {}
            }
            let help = crate::intelligence::workspace::setup_help::execute(
                state,
                &crate::intelligence::ExecutionContext {
                    organization_id: org,
                    actor_id: admin,
                    initiating_actor_id: admin,
                    conversation_id: (record != "none").then_some(id),
                    audience: vec![admin],
                    project_id: Some(project),
                    resource_id: None,
                    policy_revision: 1,
                    external_grant_id: None,
                    capabilities: vec![],
                },
                json!({"topic": "telemetry"}),
            )
            .await?;
            let answer = help["answer"].as_str().unwrap_or_default();
            let (usual, own) = match named {
                true => (NAMED, OWN_NAMED),
                false => (COUNTED, OWN_COUNTED),
            };
            assert!(
                answer.contains(usual) && answer.contains(own),
                "{case}: {answer}"
            );
            // The whole result, not only the answer: the agent reads all of it.
            if !named {
                let all = help.to_string();
                assert!(
                    !all.contains("Riley") && !all.contains("secret-ops"),
                    "{case}: {all}"
                );
            }
        }
        // A connected agent answers its own person.
        let grant = crate::agent_access::Grant {
            id: Uuid::new_v4(),
            actor_id: admin,
            org_id: org,
            project_id: project,
            client_id: "names".into(),
        };
        let mcp = crate::system_mcp::signals::sources(state, &grant, None).await?;
        let answer = mcp["answer"].as_str().unwrap();
        assert!(
            answer.contains(NAMED) && answer.contains(OWN_NAMED),
            "{mcp}"
        );

        // A service with its own alerts is named with its own people, not the project's.
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',$1::text,now()+interval '1 hour')")
            .bind(connection).bind(admin).bind(org).bind(project).execute(pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'UMAYA',$3,$4)")
            .bind(Uuid::new_v4()).bind(install).bind(admin).bind(connection).execute(pool).await?;
        sqlx::query(
            "UPDATE telemetry_incident_destinations SET notify_adders=false WHERE project_id=$1",
        )
        .bind(project)
        .execute(pool)
        .await?;
        for actor in [admin, member] {
            let guide = assert_parity(state, org, project, actor).await?;
            let answer = guide["answer"].as_str().unwrap();
            assert!(
                answer.contains("When one opens, I will DM Maya Lee and post in #secret-ops. Some services have their own alerts instead: ")
                    && answer.contains(OWN_NAMED),
                "{answer}"
            );
        }
        Ok(())
    }

    async fn start_signals(fixture: Fixture) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/telemetry/credentials", get(credentials))
            .route("/v1/telemetry/sources", get(sources))
            .with_state(fixture);
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        format!("http://{addr}")
    }

    async fn seed(pool: &sqlx::PgPool) -> anyhow::Result<(AppState, Uuid, Uuid, Uuid, Uuid, Uuid)> {
        let state = AppState {
            pool: pool.clone(),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "https://foundry.tryhamster.com".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "telemetry-setup-guide".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        };
        let admin = Uuid::new_v4();
        let member = Uuid::new_v4();
        let outsider = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users(id,name) VALUES($1,'Maya Lee'),($2,'Riley Chen'),($3,'Outsider')",
        )
        .bind(admin)
        .bind(member)
        .bind(outsider)
        .execute(pool)
        .await?;
        let org = state.authz.bootstrap_org(admin).await?;
        sqlx::query(
            "INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true),($1,$3,true)",
        )
        .bind(org)
        .bind(member)
        .bind(outsider)
        .execute(pool)
        .await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Foundry','foundry')")
            .bind(project)
            .bind(org)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) VALUES($1,$2,$1,$2,'project',$3,true)")
            .bind(project)
            .bind(org)
            .bind(admin)
            .execute(pool)
            .await?;
        let admin_role: Uuid = sqlx::query_scalar(
            "SELECT id FROM authz_roles WHERE org_id=$1 AND name='Admin' LIMIT 1",
        )
        .bind(org)
        .fetch_one(pool)
        .await?;
        let contributor: Uuid = sqlx::query_scalar(
            "SELECT id FROM authz_roles WHERE org_id=$1 AND name='Contributor' LIMIT 1",
        )
        .bind(org)
        .fetch_one(pool)
        .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow'),($6,$2,$3,'user',$7,$8,'allow')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(admin)
            .bind(admin_role)
            .bind(Uuid::new_v4())
            .bind(member)
            .bind(contributor)
            .execute(pool)
            .await?;
        sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id=$1")
            .bind(org)
            .execute(pool)
            .await?;
        Ok((state, org, project, admin, member, outsider))
    }

    fn configure_signals(org: Uuid, project: Uuid, url: &str, private: bool) {
        let mut grant = json!({
            "organizationId": org,
            "tenantId": "tenant-guide",
            "signalsToken": "repository-operator"
        });
        if private {
            grant["signalsConnection"] = json!({
                "studioProjectId": project,
                "url": url,
                "token": "platform-operator"
            });
        }
        let credentials = json!({ project.to_string(): grant });
        // SAFETY: this ignored probe owns process configuration for its run.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string());
            std::env::set_var("STUDIO_SIGNALS_URL", url);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "telemetry-setup-guide-fixture-secret-long-enough",
            );
        }
    }

    fn expected_link(project: Uuid) -> String {
        links::project_settings(
            "https://foundry.tryhamster.com",
            project,
            ProjectSettingsPage::Telemetry,
        )
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_setup_guide_covers_every_state_by_role_and_audience() -> anyhow::Result<()> {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("telemetry_setup_guide", exercise).await
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let (state, org, project, admin, member, outsider) = seed(&pool).await?;
        sqlx::query(
            "UPDATE projects SET backend_tenant_id='tenant-guide', backend_project_id=$2 WHERE id=$1",
        )
        .bind(project)
        .bind(project.to_string())
        .execute(&pool)
        .await?;
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','our-git-guide','organization',$2,'our-git-guide','our-git-guide','our-git-guide','active')")
            .bind(connection)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/foundry','main',true)")
            .bind(connection)
            .bind(project)
            .execute(&pool)
            .await?;

        unsafe {
            std::env::remove_var("STUDIO_BACKEND_CREDENTIALS_JSON");
            std::env::remove_var("STUDIO_SIGNALS_URL");
        }
        let not_connected_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(not_connected_admin["state"], "not_connected");
        assert_eq!(not_connected_admin["link"], expected_link(project));
        assert_eq!(not_connected_admin["offerThread"], false);
        assert!(not_connected_admin["envLines"].is_null());
        assert!(not_connected_admin["threadBrief"].is_null());
        assert!(!contains_token_key(&not_connected_admin));
        let not_connected_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(not_connected_member["state"], "not_connected");
        assert_eq!(not_connected_member["canAdd"], false);
        let mut covered = Vec::new();
        for actor in [admin, member] {
            covered.push(assert_parity(&state, org, project, actor).await?["state"].clone());
        }

        let fixture = Fixture::default();
        let url = start_signals(fixture.clone()).await;
        configure_signals(org, project, &url, false);

        let no_app_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(no_app_admin["state"], "no_application");
        assert_eq!(no_app_admin["canAdd"], true);
        assert_eq!(no_app_admin["offerThread"], true);
        assert_eq!(no_app_admin["link"], expected_link(project));
        assert!(
            no_app_admin["whoCanAdd"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "Maya Lee")
        );
        assert!(!contains_token_key(&no_app_admin));

        let no_app_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(no_app_member["state"], "no_application");
        assert_eq!(no_app_member["canAdd"], false);
        assert!(
            no_app_member["answer"]
                .as_str()
                .unwrap()
                .contains("Maya Lee")
        );

        let shared = setup_guide(&state, admin, &[admin, member], org, project).await?;
        assert_eq!(shared["state"], "no_application");
        assert_eq!(shared["canAdd"], false);
        assert!(
            shared["answer"]
                .as_str()
                .unwrap()
                .contains("Maya Lee can do it here")
        );

        let mixed = setup_guide(&state, admin, &[admin, outsider], org, project).await?;
        assert!(mixed["state"].is_null());
        assert_eq!(mixed["whoCanAdd"], json!([]));
        assert!(mixed["envLines"].is_null());
        assert!(mixed["threadBrief"].is_null());
        assert!(!mixed.to_string().contains("Maya Lee"));
        assert_eq!(mixed["canAdd"], false);
        for actor in [admin, member] {
            covered.push(assert_parity(&state, org, project, actor).await?["state"].clone());
        }

        // A second repository: the person chooses, and nothing names either one.
        let second = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','our-git-second','organization',$2,'our-git-second','our-git-second','our-git-second','active')")
            .bind(second)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/a-library','main',true)")
            .bind(second)
            .bind(project)
            .execute(&pool)
            .await?;
        for actor in [admin, member] {
            let several = assert_parity(&state, org, project, actor).await?;
            assert_eq!(several["chooseRepository"], true);
            assert_eq!(several["setUp"], json!({"projectId": project}));
            let text = several.to_string();
            assert!(
                !text.contains("a-library") && !text.contains("`foundry`"),
                "{text}"
            );
            let named = setup_guide_with(
                &state,
                actor,
                &[actor],
                org,
                project,
                KnownCredentials::Fetch,
                Some("a-library"),
                None,
                true,
            )
            .await?;
            assert_eq!(named["chooseRepository"], false);
            let brief = named["threadBrief"].as_str().unwrap_or_default();
            assert!(brief.contains("a-library"), "{brief}");
        }
        sqlx::query("DELETE FROM our_git_repositories WHERE full_name='gethamster/a-library'")
            .execute(&pool)
            .await?;

        *fixture.items.lock().unwrap() = vec![json!({
            "id": "cred-1",
            "name": "checkout",
            "project_id": project.to_string(),
            "tenant_id": "tenant-guide",
            "scope": "product",
            "environment": "production"
        })];
        let waiting_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(waiting_admin["state"], "waiting_first_batch");
        let waiting_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(waiting_member["state"], "waiting_first_batch");
        assert_eq!(waiting_member["canAdd"], false);
        for actor in [admin, member] {
            covered.push(assert_parity(&state, org, project, actor).await?["state"].clone());
        }

        fixture.items.lock().unwrap()[0]["last_received_at"] = json!("2026-01-01T00:00:00Z");
        let sending_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(sending_admin["state"], "sending");
        let sending_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(sending_member["state"], "sending");
        for actor in [admin, member] {
            covered.push(assert_parity(&state, org, project, actor).await?["state"].clone());
        }

        // An application that stopped, then a silent production one next to one that sends: the
        // same words and facts on every surface, and the setup button stays.
        let stopped = assert_parity(&state, org, project, admin).await?;
        assert_eq!(stopped["productionState"], "stopped");
        let answer = stopped["answer"].as_str().unwrap();
        assert!(
            answer
                .contains("`checkout` (production) has sent nothing since 1 Jan 2026, 00:00 UTC."),
            "{answer}"
        );
        {
            let mut items = fixture.items.lock().unwrap();
            let mut dev = items[0].clone();
            dev["name"] = json!("checkout-dev");
            dev["environment"] = json!("development");
            dev["last_received_at"] = json!(chrono::Utc::now());
            items[0]["last_received_at"] = json!("");
            items.insert(0, dev);
        }
        for actor in [admin, member] {
            let silent = assert_parity(&state, org, project, actor).await?;
            assert_eq!(silent["productionState"], "never_sent");
            assert_eq!(silent["setUp"], json!({"projectId": project}));
            let answer = silent["answer"].as_str().unwrap();
            assert!(
                answer.starts_with(
                    "In Foundry, `checkout` (production) has not sent any telemetry yet"
                ),
                "{answer}"
            );
        }

        // Asked for another application, a guessed project still gets the button, and the answer
        // still says how to correct the guess.
        let another = crate::intelligence::workspace::setup_help::telemetry_help(
            &state,
            admin,
            &[admin],
            org,
            project,
            true,
            Some(crate::chat::slack::views::telemetry_setup::Asker {
                direct: true,
                is_admin: true,
                keeps_tokens: true,
            }),
            None,
            Some(&NewApplication {
                name: Some("jobs".into()),
                environment: Some("production".into()),
            }),
            true,
        )
        .await?;
        assert_eq!(
            another["setUp"],
            json!({"projectId": project, "another": ANOTHER,
                "newApplication": {"name": "jobs", "environment": "production"}})
        );
        let answer = another["answer"].as_str().unwrap();
        assert!(
            answer.contains("Do you want to add `jobs` (production) as another application?")
                && answer.ends_with("Wrong project? Reply with the right one."),
            "{answer}"
        );
        assert_eq!(another["nextStep"]["action"], another["answer"]);

        // In a channel the reader may not be an admin. The question stands in both texts, and
        // neither sends them to an admin. Where no button follows, the next step is the link.
        for (asker, asks) in [
            (
                Some(crate::chat::slack::views::telemetry_setup::Asker {
                    direct: false,
                    is_admin: false,
                    keeps_tokens: true,
                }),
                true,
            ),
            (None, false),
        ] {
            let channel = crate::intelligence::workspace::setup_help::telemetry_help(
                &state,
                member,
                &[member],
                org,
                project,
                false,
                asker,
                None,
                Some(&NewApplication {
                    name: Some("jobs".into()),
                    environment: Some("production".into()),
                }),
                false,
            )
            .await?;
            let (answer, next) = (&channel["answer"], &channel["nextStep"]["action"]);
            let text = answer.as_str().unwrap();
            assert_eq!(answer == next, asks, "{answer} {next}");
            assert_eq!(text.contains("Do you want to add"), asks, "{text}");
            assert_eq!(text.contains("needs a project admin"), !asks, "{text}");
        }

        assert_names_only_in_a_private_answer(&state, org, project, admin, member).await?;

        fixture.down.store(true, Ordering::SeqCst);
        let unreachable = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(unreachable["state"], "unreachable");
        assert!(unreachable["envLines"].is_null());
        let unreachable_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(unreachable_member["state"], "unreachable");
        assert_eq!(unreachable_member["canAdd"], false);
        for actor in [admin, member] {
            covered.push(assert_parity(&state, org, project, actor).await?["state"].clone());
        }
        fixture.down.store(false, Ordering::SeqCst);

        // Its own connection to the Signals the public address feeds: as in any project.
        configure_signals(org, project, &url, true);
        for actor in [admin, member] {
            assert_eq!(
                assert_parity(&state, org, project, actor).await?["state"],
                "sending"
            );
        }
        let own = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(own["canAdd"], true);
        for item in fixture.items.lock().unwrap().iter_mut() {
            item["scope"] = json!("system");
        }
        let installer = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(installer["state"], "no_application");

        // A separate Signals: the public address cannot take a token from it.
        // SAFETY: this ignored probe owns process configuration for its run.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_SIGNALS_URL", "http://127.0.0.1:1")
        };
        let platform_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(platform_admin["state"], "platform_source");
        assert_eq!(platform_admin["canAdd"], false);
        assert_eq!(platform_admin["offerThread"], false);
        assert!(platform_admin["threadBrief"].is_null());
        assert!(platform_admin["envLines"].is_null());
        let platform_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(platform_member["state"], "platform_source");
        for actor in [admin, member] {
            covered.push(assert_parity(&state, org, project, actor).await?["state"].clone());
        }
        for expected in [
            SetupState::NotConnected,
            SetupState::PlatformSource,
            SetupState::NoApplication,
            SetupState::WaitingFirstBatch,
            SetupState::Sending,
            SetupState::Unreachable,
        ] {
            let count = covered.iter().filter(|s| **s == expected.as_str()).count();
            assert_eq!(
                count,
                2,
                "parity covers {} for admin and member",
                expected.as_str()
            );
        }

        Ok(())
    }
}
