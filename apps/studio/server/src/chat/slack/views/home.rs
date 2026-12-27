//! Rebuild from live, member-scoped records on open, on every click and when something the
//! member follows changes. Home leads with a short pulse band drawn for this person and
//! project, then one tab of one-row items at a time (Needs you, Building, Shipped, My
//! threads), an ask box, the team board and one footer line. Images are uploaded to Slack and named as `slack_file`, because Slack
//! cannot fetch from a private instance.
mod art;
pub(super) mod blocks;
mod cache;
mod canvas;
mod charts;
mod data;
#[cfg(test)]
pub(in crate::chat::slack::views) mod home_only_tests;
mod images;
pub(super) mod inbox;
mod model;
pub(super) mod needs;
pub(super) mod refresh;
pub(super) mod review;

use super::*;
use crate::chat::prompts;
use blocks::{ASK, ASK_BLOCK, MENU, MORE, OPEN, ROW, SUGGEST, TAB, Tab};
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(super) const OVERVIEW: &str = "hamster_overview";
pub(super) const TASKS: &str = "hamster_tasks";
pub(super) const SWITCH: &str = "hamster_project";
pub(super) const SET_DEFAULT_PROJECT: &str = "hamster_default_project";
pub(super) const THREAD_ACTION: &str = "hamster_thread_action";
pub(super) const PROFILE: &str = "hamster_profile";
/// A background redraw after something the member follows changed.
pub(super) const REFRESH: &str = "hamster_home_refresh";
pub(super) use blocks::REVIEW;

const TABS_BLOCK: &str = "hamster_home_tabs";

/// Whether `key` is an action Home handles (some carry a suffix to stay unique in a block).
pub(super) fn handles(key: &str) -> bool {
    matches!(
        key,
        SWITCH
            | SET_DEFAULT_PROJECT
            | THREAD_ACTION
            | TASKS
            | OVERVIEW
            | PROFILE
            | REVIEW
            | MORE
            | ROW
            | ASK
            | MENU
            | OPEN
            | needs::ACK
            | needs::SEEN
            | needs::REPLY
    ) || key.starts_with(&format!("{TAB}:"))
        || key.starts_with(&format!("{SUGGEST}:"))
}

/// A snoozed row stays off Home until this long after the click.
const SNOOZE: Duration = Duration::from_secs(24 * 3600);
/// Maximum number of users and per-user snoozes retained in memory.
const MAX_SNOOZE_USERS: usize = 2048;
const MAX_SNOOZES_PER_USER: usize = 128;
/// Snoozed row keys and when each was snoozed, per install and Slack user.
type Snoozes = HashMap<(Uuid, String), HashMap<String, Instant>>;
static SNOOZED: LazyLock<Mutex<Snoozes>> = LazyLock::new(Mutex::default);

fn snoozed(install: Uuid, user: &str) -> HashSet<String> {
    let mut all = SNOOZED.lock().unwrap_or_else(|p| p.into_inner());
    let key = (install, user.to_owned());
    let Some(mine) = all.get_mut(&key) else {
        return HashSet::new();
    };
    mine.retain(|_, until| until.elapsed() < SNOOZE);
    let keys: HashSet<String> = mine.keys().cloned().collect();
    if mine.is_empty() {
        all.remove(&key);
    }
    keys
}

fn snooze_in(
    all: &mut Snoozes,
    install: Uuid,
    user: &str,
    row_key: &str,
    now: Instant,
    max_users: usize,
    max_per_user: usize,
) {
    let user_key = (install, user.to_owned());
    if !all.contains_key(&user_key) && all.len() >= max_users {
        all.retain(|_, m| {
            m.retain(|_, at| now.saturating_duration_since(*at) < SNOOZE);
            !m.is_empty()
        });
        while all.len() >= max_users {
            let Some(oldest_user) = all
                .iter()
                .min_by_key(|(_, m)| m.values().max().copied())
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            all.remove(&oldest_user);
        }
    }
    let mine = all.entry(user_key).or_default();
    if !mine.contains_key(row_key) && mine.len() >= max_per_user {
        mine.retain(|_, at| now.saturating_duration_since(*at) < SNOOZE);
        while mine.len() >= max_per_user {
            let Some(oldest_key) = mine
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            mine.remove(&oldest_key);
        }
    }
    mine.insert(row_key.to_owned(), now);
}

fn snooze(install: Uuid, user: &str, key: &str) {
    snooze_in(
        &mut SNOOZED.lock().unwrap_or_else(|p| p.into_inner()),
        install,
        user,
        key,
        Instant::now(),
        MAX_SNOOZE_USERS,
        MAX_SNOOZES_PER_USER,
    );
}

fn error_view(error: AppError) -> Value {
    let message = match error {
        AppError::Unauthorized => LINK,
        AppError::Forbidden | AppError::NotFound => {
            "You can't read this project. Open Home again to see your projects."
        }
        _ => {
            tracing::warn!(%error,"Slack Home unavailable");
            RETRY
        }
    };
    json!({"type":"home","blocks":[section(message)]})
}

pub(super) async fn publish(
    state: &AppState,
    install: &Install,
    user: &str,
    event: &Value,
) -> AppResult<()> {
    let started = Instant::now();
    let action = word(&event["action"]).unwrap_or(OVERVIEW);
    // Opening a link already happened in the member's browser; nothing to redraw.
    let choice = word(&event["raw"]["actions"][0]["selected_option"]["value"]).unwrap_or("");
    if action == OPEN || (action == ROW && choice.starts_with("open:")) {
        return Ok(());
    }
    let is_refresh = action == REFRESH;
    let action_gen = (!is_refresh).then(|| cache::bump_generation(install.id, user));
    let is_snooze = action == ROW && choice.starts_with("snooze:");
    let is_tab = action.starts_with(&format!("{TAB}:"));
    let is_fast_path_action = is_tab || action == MORE || is_snooze || action == SWITCH;

    let (view, cache_status, revalidation) = if is_fast_path_action {
        match try_fast_path(state, install, user, event, action, choice, is_snooze).await {
            Ok(Some(hit)) => (hit.view, hit.cache_status, hit.revalidation),
            Ok(None) => match build(state, install, user, event).await {
                Ok(view) => (view, "miss", None),
                Err(error) => (error_view(error), "miss_err", None),
            },
            Err(error) => (error_view(error), "auth_err", None),
        }
    } else {
        let status = if action == MENU && choice == "refresh" {
            "bypass"
        } else {
            "live"
        };
        match build(state, install, user, event).await {
            Ok(view) => (view, status, None),
            // The member pressed nothing: a Home they may still read stays as it is.
            Err(error)
                if is_refresh
                    && !matches!(
                        error,
                        AppError::Unauthorized | AppError::Forbidden | AppError::NotFound
                    ) =>
            {
                tracing::warn!(%error, "Slack Home not redrawn");
                return Ok(());
            }
            Err(error) => (error_view(error), status, None),
        }
    };
    let build_ms = started.elapsed().as_millis();
    let hash = word(&event["raw"]["view"]["hash"]).map(str::to_owned);
    let send_started = Instant::now();
    let published_hash = send(install, user, view.clone(), hash.as_deref(), !is_refresh).await?;
    let send_ms = send_started.elapsed().as_millis();
    if let (Some(team), Some(metadata)) = (word(&event["team"]), word(&view["private_metadata"])) {
        if is_refresh {
            if let Some(new_hash) = published_hash.as_deref() {
                refresh::update_hash(install.id, user, new_hash);
            }
        } else {
            refresh::remember(install.id, user, team, metadata, published_hash.as_deref());
        }
    }
    tracing::info!(
        action,
        cache = cache_status,
        build_ms = build_ms as u64,
        send_ms = send_ms as u64,
        total_ms = started.elapsed().as_millis() as u64,
        "Slack Home published"
    );
    if let Some(reval) = revalidation
        && let Some(guard) = cache::try_acquire_revalidation(reval.key)
    {
        let state = state.clone();
        let install = install.clone();
        let user = user.to_owned();
        let expected_gen = action_gen.unwrap_or(0);
        tokio::spawn(async move {
            revalidate_in_background(
                state,
                install,
                user,
                reval,
                published_hash,
                expected_gen,
                guard,
            )
            .await;
        });
    }
    Ok(())
}

/// What Home shows when Slack refuses it: the tabs, so the member can still move, and why the
/// list is missing. Without it the previous Home stays and looks current.
fn refused_view(view: &Value) -> Value {
    let tabs = view["blocks"].as_array().into_iter().flatten();
    let mut blocks: Vec<Value> = tabs
        .filter(|block| block["block_id"] == TABS_BLOCK)
        .cloned()
        .collect();
    blocks.push(section(
        "Slack can't show this list. Pick another tab, or choose Open Hamster in the menu above.",
    ));
    json!({"type":"home","blocks":blocks,
        "private_metadata":view["private_metadata"].as_str().unwrap_or("")})
}

/// `views.publish`, waiting briefly for just-uploaded images to become usable. If Slack still
/// refuses them, Home is published without images, then as [`refused_view`].
/// Returns Slack's new `view.hash` when published, or `None` when a background redraw
/// (`retry_on_hash_conflict = false`) aborts on `hash_conflict`.
async fn send(
    install: &Install,
    user: &str,
    view: Value,
    hash: Option<&str>,
    retry_on_hash_conflict: bool,
) -> AppResult<Option<String>> {
    send_with(
        install.id,
        user,
        view,
        hash,
        retry_on_hash_conflict,
        |body| async { api::request(&install.token, "views.publish", body).await },
    )
    .await
}

async fn send_with<F, Fut>(
    install_id: Uuid,
    user: &str,
    view: Value,
    hash: Option<&str>,
    retry_on_hash_conflict: bool,
    mut request: F,
) -> AppResult<Option<String>>
where
    F: FnMut(Value) -> Fut,
    Fut: std::future::Future<Output = AppResult<Value>>,
{
    let body = |view: &Value, hash: Option<&str>| {
        let mut body = json!({"user_id":user,"view":view});
        if let Some(hash) = hash {
            body["hash"] = json!(hash);
        }
        api::drop_empty_text(&mut body["view"]);
        body
    };
    let mut current_hash = hash.map(str::to_owned);
    let mut allow_retry = retry_on_hash_conflict;
    let mut refusal = Value::Null;
    for attempt in 0..4u64 {
        let answer = request(body(&view, current_hash.as_deref())).await?;
        if answer["ok"] == true {
            return Ok(word(&answer["view"]["hash"]).map(str::to_owned));
        }
        if answer["error"] == "hash_conflict" {
            if !allow_retry {
                tracing::debug!(
                    install = %install_id,
                    user,
                    "Slack Home background refresh skipped on hash_conflict"
                );
                return Ok(None);
            }
            // A newer Home is already showing: publish this one over it.
            current_hash = None;
            allow_retry = false;
            continue;
        }
        let last = format!(
            "{} {}",
            answer["error"], answer["response_metadata"]["messages"]
        );
        refusal = answer;
        if !last.contains("slack_file")
            && !last.contains("invalid_blocks")
            && !last.contains("downloading image")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(700 * (attempt + 1))).await;
    }
    api::log_view_refusal("views.publish", &refusal);
    images::forget(install_id);
    let notice = refused_view(&view);
    let mut answer = request(body(&without_images(view), current_hash.as_deref())).await?;
    if answer["ok"] != true && answer["error"] != "hash_conflict" {
        api::log_view_refusal("views.publish", &answer);
        answer = request(body(&notice, current_hash.as_deref())).await?;
    }
    if answer["ok"] != true {
        if answer["error"] == "hash_conflict" && !allow_retry {
            return Ok(None);
        }
        return Err(AppError::Unavailable(format!(
            "Slack refused views.publish ({}).",
            answer["error"]
        )));
    }
    Ok(word(&answer["view"]["hash"]).map(str::to_owned))
}

pub(super) fn without_images(mut view: Value) -> Value {
    if let Some(blocks) = view["blocks"].as_array_mut() {
        blocks.retain(|b| b["type"] != "image");
        for block in blocks.iter_mut().filter(|b| b["type"] == "context") {
            if let Some(elements) = block["elements"].as_array_mut() {
                elements.retain(|e| e["type"] != "image");
            }
        }
    }
    view
}

/// Sends a question to Chief as the member; the answer arrives in their direct messages.
async fn ask(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    project: Uuid,
    key: &str,
    question: &str,
) -> AppResult<()> {
    let form = Form {
        user: user.to_owned(),
        connection: person.connection,
        request: Request::Start { source: None },
    };
    let fields = json!({"project":project,"mode":"ask","request":cut(question, 2000)});
    queue(
        state,
        install.id,
        &cut(&format!("home-ask:{key}:{user}"), 200),
        form,
        fields,
    )
    .await
}

fn metadata(previous: &Value, key: &str) -> Option<String> {
    word(&previous[key]).map(str::to_owned)
}

async fn fetch_me(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<String> {
    let me: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(actor)
        .fetch_optional(pool)
        .await?;
    Ok(me.unwrap_or_else(|| "You".to_owned()))
}

async fn check_update_notice(
    state: &AppState,
    install: &Install,
    person: &Member,
) -> AppResult<bool> {
    let check_update_admin =
        install.managed && install.app_version < super::super::MANIFEST_VERSION;
    if !check_update_admin {
        return Ok(false);
    }
    Ok(state
        .authz
        .check(person.actor, person.org, person.org, "manage_org")
        .await
        .is_ok())
}

struct Revalidation {
    key: cache::SnapshotKey,
    team: String,
    tab: Tab,
    expanded: bool,
    phase1_fingerprint: [u8; 32],
}

struct FastPathHit {
    view: Value,
    cache_status: &'static str,
    revalidation: Option<Revalidation>,
}

fn should_publish_revalidation(
    expected_gen: u64,
    current_gen: u64,
    phase1_fingerprint: [u8; 32],
    fresh_fingerprint: [u8; 32],
) -> bool {
    current_gen == expected_gen && fresh_fingerprint != phase1_fingerprint
}

async fn try_fast_path(
    state: &AppState,
    install: &Install,
    user: &str,
    event: &Value,
    clicked: &str,
    selected: &str,
    is_snooze: bool,
) -> AppResult<Option<FastPathHit>> {
    let raw = &event["raw"];
    if raw["view"]["type"] != "home" {
        return Ok(None);
    }
    let team = word(&event["team"]).ok_or(AppError::Forbidden)?;
    let person = member(state, install.id, user, team).await?;
    let previous = word(&raw["view"]["private_metadata"])
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    if id(&previous["connection"]) != Some(person.connection) {
        return Err(AppError::Unauthorized);
    }
    let project_id = if clicked == SWITCH {
        let Some(pid) = selected.parse::<Uuid>().ok() else {
            return Ok(None);
        };
        pid
    } else {
        let Some(pid) = id(&previous["project"]) else {
            return Ok(None);
        };
        pid
    };
    let key = cache::SnapshotKey {
        install_id: install.id,
        org_id: person.org,
        actor_id: person.actor,
        connection_id: person.connection,
        project_id,
    };
    if let Err(error) = state
        .authz
        .check(person.actor, person.org, project_id, "read")
        .await
    {
        cache::evict_key(&key);
        return Err(error);
    }
    let (cached, is_stale) = match cache::get(&key) {
        cache::Lookup::Fresh(snapshot) => (snapshot, false),
        cache::Lookup::Stale(snapshot) => (snapshot, true),
        cache::Lookup::Miss => return Ok(None),
    };
    let Some(project) = cached.projects.iter().find(|p| p.id == project_id) else {
        cache::evict_key(&key);
        return Ok(None);
    };
    if is_snooze && let Some(row_key) = selected.strip_prefix("snooze:") {
        snooze(install.id, user, row_key);
    }
    let switched_tab = clicked
        .strip_prefix(&format!("{TAB}:"))
        .and_then(Tab::parse);
    let tab = switched_tab
        .or_else(|| metadata(&previous, "tab").as_deref().and_then(Tab::parse))
        .unwrap_or(Tab::Needs);
    let expanded = clicked == MORE
        || (switched_tab.is_none() && clicked != SWITCH && previous["expanded"] == true);
    let snoozed_rows = snoozed(install.id, user);
    let snapshot = cached.read.snapshot.without_snoozed(&snoozed_rows);
    let view = render_view(
        state,
        install,
        user,
        &person,
        project,
        &cached.projects,
        cached.default_project,
        &snapshot,
        &cached.read.merges,
        &cached.profile,
        &cached.me,
        cached.show_update_notice,
        tab,
        expanded,
        None,
    )
    .await;
    Ok(Some(FastPathHit {
        view,
        cache_status: if is_stale { "hit_stale" } else { "hit_fresh" },
        revalidation: is_stale.then(|| Revalidation {
            key,
            team: team.to_owned(),
            tab,
            expanded,
            phase1_fingerprint: cached.fingerprint,
        }),
    }))
}

async fn revalidate_in_background(
    state: AppState,
    install: Install,
    user: String,
    reval: Revalidation,
    phase1_hash: Option<String>,
    expected_gen: u64,
    _guard: cache::InFlightGuard,
) {
    let started = Instant::now();
    let person = match member(&state, install.id, &user, &reval.team).await {
        Ok(person) if person.connection == reval.key.connection_id => person,
        _ => {
            cache::evict_key(&reval.key);
            return;
        }
    };
    let Ok(projects) = project_routing::readable_rows(&state, person.actor, person.org, None).await
    else {
        return;
    };
    let Some(project) = projects
        .iter()
        .find(|p| p.id == reval.key.project_id)
        .cloned()
    else {
        cache::evict_key(&reval.key);
        return;
    };
    let grant = match grant(&state, install.id, &user, project.id, person.connection).await {
        Ok(grant) => grant,
        Err(_) => {
            cache::evict_key(&reval.key);
            return;
        }
    };
    let Ok((read, show_update_notice, profile, me)) = tokio::try_join!(
        data::read(&state, &grant),
        check_update_notice(&state, &install, &person),
        updates::effective_slack(&state.pool, person.org, person.actor),
        fetch_me(&state.pool, person.actor),
    ) else {
        return;
    };
    // Only the member's own choice: the project of their Slack grant is not a default.
    let default_project = person.dm_project;
    let fingerprint = cache::fingerprint(
        &read,
        &projects,
        default_project,
        &profile,
        show_update_notice,
    );
    let fresh = cache::HomeSnapshot {
        read,
        projects,
        default_project,
        show_update_notice,
        profile,
        me,
        computed_at: Instant::now(),
        fingerprint,
    };
    cache::insert(reval.key, fresh.clone());

    let current_gen = cache::current_generation(install.id, &user);
    if !should_publish_revalidation(
        expected_gen,
        current_gen,
        reval.phase1_fingerprint,
        fingerprint,
    ) {
        tracing::debug!(
            user = %user,
            expected_gen,
            current_gen,
            changed = fingerprint != reval.phase1_fingerprint,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Slack Home SWR revalidation skipped publish"
        );
        return;
    }

    let snoozed_rows = snoozed(install.id, &user);
    let snapshot = fresh.read.snapshot.without_snoozed(&snoozed_rows);
    let view = render_view(
        &state,
        &install,
        &user,
        &person,
        &project,
        &fresh.projects,
        fresh.default_project,
        &snapshot,
        &fresh.read.merges,
        &fresh.profile,
        &fresh.me,
        fresh.show_update_notice,
        reval.tab,
        reval.expanded,
        None,
    )
    .await;

    if cache::current_generation(install.id, &user) != expected_gen {
        tracing::debug!(
            user = %user,
            expected_gen,
            "Slack Home SWR revalidation aborted after render due to newer click"
        );
        return;
    }

    match send(&install, &user, view, phase1_hash.as_deref(), false).await {
        Ok(Some(new_hash)) => {
            refresh::update_hash(install.id, &user, &new_hash);
            tracing::info!(
                user = %user,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Slack Home SWR revalidation published updated view"
            );
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "Slack Home SWR revalidation publish failed");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn render_view(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    project: &project_routing::ProjectCandidate,
    projects: &[project_routing::ProjectCandidate],
    default_project: Option<Uuid>,
    snapshot: &model::Snapshot,
    merges: &[data::Merge],
    profile: &str,
    me: &str,
    show_update_notice: bool,
    tab: Tab,
    expanded: bool,
    question: Option<&str>,
) -> Value {
    let slack = art::profile(install, user).await;
    let first = me.split_whitespace().next().unwrap_or(me).to_owned();
    let header = art::Header {
        project: &project.name,
        person: &first,
        offset: slack.offset,
    };
    let rows = tab.rows(snapshot);
    // Needs you shows no evidence image, so it uploads none.
    let shown = &rows[..rows.len().min(if tab == Tab::Needs {
        0
    } else if expanded {
        blocks::MOST
    } else {
        blocks::FIRST
    })];
    let (pulse, mut pictures, latest) = tokio::join!(
        art::pulse(install, &header, snapshot, merges),
        art::art(state, install, &snapshot.team),
        art::latest(state, install, person.org, person.actor, project.id, shown),
    );
    pictures.latest = latest;
    compose(&Page {
        origin: state.config.origin(),
        app_version: install.app_version,
        connection: person.connection,
        project,
        projects,
        default_project,
        snapshot,
        profile,
        show_update_notice,
        tab,
        expanded,
        question,
        pulse,
        art: &pictures,
        now: chrono::Utc::now(),
    })
}

/// Everything one Home render shows, gathered before any block is chosen.
struct Page<'a> {
    origin: &'a str,
    app_version: i64,
    connection: Uuid,
    project: &'a project_routing::ProjectCandidate,
    projects: &'a [project_routing::ProjectCandidate],
    default_project: Option<Uuid>,
    snapshot: &'a model::Snapshot,
    profile: &'a str,
    show_update_notice: bool,
    tab: Tab,
    expanded: bool,
    question: Option<&'a str>,
    pulse: Option<Value>,
    art: &'a blocks::Art,
    now: chrono::DateTime<chrono::Utc>,
}

/// Home within the size Slack takes: whole rows go until it fits.
fn compose(page: &Page<'_>) -> Value {
    let mut allowed = blocks::VIEW_BYTES;
    loop {
        let view = compose_within(page, allowed);
        let over = view.to_string().len().saturating_sub(blocks::VIEW_BYTES);
        if over == 0 {
            return view;
        }
        let all = view["blocks"].as_array().into_iter().flatten();
        let layouts = all.filter(|b| b["label"] == blocks::ITEMS);
        let rows: usize = layouts.map(|b| b.to_string().len()).sum();
        if rows == 0 {
            return refused_view(&view);
        }
        // Less than these rows took, so at least one of them goes.
        allowed = rows.saturating_sub(over);
    }
}

/// Home in Block Kit: the pulse band, the tab bar, one scope line, the rows, then the ask box,
/// the team board and one footer line with the direct-message setting.
fn compose_within(page: &Page<'_>, bytes: usize) -> Value {
    let Page {
        project,
        projects,
        snapshot,
        tab,
        ..
    } = *page;
    let mut blocks = Vec::new();
    blocks.extend(page.pulse.clone());
    let mut controls = blocks::tabs(snapshot, tab);
    if projects.len() > 1 {
        controls.push(project_menu(projects, project.id));
    }
    let mut menu = vec![json!({"text":plain("Refresh"),"value":"refresh"})];
    if Some(project.id) != page.default_project && projects.len() > 1 {
        menu.push(json!({"text":plain("Make this my DM project"),"value":format!("default:{}", project.id)}));
    }
    menu.push(json!({"text":plain("Open Hamster"),"value":"open:hamster","url":page.origin}));
    controls.push(json!({"type":"overflow","action_id":MENU,"options":menu}));
    blocks.push(json!({"type":"actions","block_id":TABS_BLOCK,"elements":controls}));
    // An org admin on an outdated managed install sees the update card under the tabs.
    if page.show_update_notice {
        blocks.extend(super::super::update_notice::home_blocks(
            page.origin,
            page.app_version,
            super::super::MANIFEST_VERSION,
        ));
    }
    // Needs you leads with its own line: how many wait, and Mark all seen.
    if tab != Tab::Needs {
        blocks.push(json!({"type":"context","elements":[{"type":"mrkdwn",
            "text":subtitle(tab, snapshot, Some(project.id) == page.default_project, page.now)}]}));
    }
    let footer = footer(page.profile);
    let ask = blocks::ask(&project.name, page.question);
    let team = blocks::team_board(&snapshot.team, page.art);
    // Leave room for the fixed blocks around the list.
    let room = blocks::Room {
        blocks: 100usize.saturating_sub(blocks.len() + 1 + ask.len() + team.len() + blocks::LINE),
        bytes,
    };
    if tab == Tab::Needs {
        blocks.extend(needs::list(
            tab.rows(snapshot),
            page.expanded,
            page.now,
            project.id,
            Tab::Needs.empty(snapshot.complete),
            Some(project.id) == page.default_project,
            room,
        ));
    } else {
        blocks.extend(blocks::list(
            tab.rows(snapshot),
            page.expanded,
            page.art,
            page.now,
            tab,
            snapshot.complete,
            room,
        ));
    }
    blocks.push(json!({"type":"divider"}));
    blocks.extend(ask);
    blocks.extend(team);
    blocks.push(footer);
    json!({"type":"home","blocks":blocks,"private_metadata":
        json!({"project":project.id,"connection":page.connection,"tab":tab.key(),"expanded":page.expanded}).to_string()})
}

/// One line for the direct-message setting.
fn footer(profile: &str) -> Value {
    let levels = vec![
        option("All updates", "all"),
        option("Balanced", "balanced"),
        option("Home only", "none"),
    ];
    blocks::line(
        json!({"type":"mrkdwn","text":"*Direct messages*"}),
        select(PROFILE, levels, Some(profile)),
    )
}

async fn build(state: &AppState, install: &Install, user: &str, event: &Value) -> AppResult<Value> {
    let team = word(&event["team"]).ok_or(AppError::Forbidden)?;
    let person = member(state, install.id, user, team).await?;
    let projects = project_routing::readable_rows(state, person.actor, person.org, None).await?;
    let raw = &event["raw"];
    let action = &raw["actions"][0];
    let clicked = word(&event["action"]).unwrap_or(OVERVIEW);
    let selected = word(&action["selected_option"]["value"]).unwrap_or("");
    let previous = word(&raw["view"]["private_metadata"])
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    if raw["view"]["type"] == "home" && id(&previous["connection"]) != Some(person.connection) {
        return Err(AppError::Unauthorized);
    }
    if clicked == MENU && selected == "refresh" {
        cache::evict_connection(person.connection);
    }
    let mut default_project = person.dm_project;
    let make_default = (clicked == MENU)
        .then(|| selected.strip_prefix("default:"))
        .flatten();
    if clicked == SET_DEFAULT_PROJECT || make_default.is_some() {
        let target = make_default
            .and_then(|p| p.parse().ok())
            .or_else(|| id(&action["value"]))
            .ok_or(AppError::Forbidden)?;
        if !projects.iter().any(|p| p.id == target) {
            return Err(AppError::Forbidden);
        }
        if !crate::chat::command::set_default_project(
            &state.pool,
            person.connection,
            person.org,
            person.actor,
            target,
        )
        .await?
        {
            return Err(AppError::Unauthorized);
        }
        cache::evict_connection(person.connection);
        default_project = Some(target);
    }
    let requested = if clicked == SWITCH {
        selected.parse().ok()
    } else if make_default.is_some() || clicked == SET_DEFAULT_PROJECT {
        default_project
    } else if id(&previous["connection"]) == Some(person.connection) {
        id(&previous["project"])
    } else {
        None
    };
    let project = projects
        .iter()
        .find(|p| Some(p.id) == requested.or(default_project))
        .or_else(|| projects.first())
        .ok_or(AppError::Forbidden)?;
    let grant = grant(state, install.id, user, project.id, person.connection).await?;

    // Reopen a thread from its menu. Close thread opens a form instead (`close.rs`).
    if (clicked == ROW || clicked == THREAD_ACTION)
        && let Some(thread) = selected
            .strip_prefix("reopen:")
            .map(|rest| rest.trim_start_matches("t:"))
            .and_then(|t| t.parse::<Uuid>().ok())
    {
        let action_ts = word(&action["action_ts"]).unwrap_or("0");
        let args = json!({"threadId":thread,"reason":"Reopened from Slack Home.",
            "operationId":format!("slack-home-reopen-{thread}-{action_ts}")});
        match worker::run(state, &grant, "threads.reopen", args).await {
            Ok(_) | Err(AppError::Conflict(_)) => {
                cache::evict_project(install.id, project.id);
            }
            Err(error) => return Err(error),
        }
    }
    // Needs you: acknowledge one message, or mark all that Home lists seen.
    let value = word(&action["value"]).unwrap_or("");
    let hidden = snoozed(install.id, user);
    if inbox::act(state, &grant, clicked, selected, value, &hidden).await? {
        cache::evict_actor(install.id, person.actor);
        cache::evict_project(install.id, project.id);
    }
    if clicked == ROW
        && let Some(key) = selected.strip_prefix("snooze:")
    {
        snooze(install.id, user, key);
    }
    let profile = if clicked == PROFILE {
        let choice = Some(selected)
            .filter(|c| matches!(*c, "all" | "balanced" | "none"))
            .ok_or(AppError::Forbidden)?;
        prompts::set_slack_profile(&state.pool, install.id, user, choice)
            .await?
            .ok_or(AppError::Unauthorized)?;
        cache::evict_actor(install.id, person.actor);
        choice.to_owned()
    } else {
        updates::effective_slack(&state.pool, person.org, person.actor).await?
    };

    let switched_tab = clicked
        .strip_prefix(&format!("{TAB}:"))
        .and_then(Tab::parse);
    let tab = switched_tab
        .or_else(|| metadata(&previous, "tab").as_deref().and_then(Tab::parse))
        .unwrap_or(Tab::Needs);
    let expanded = clicked == MORE
        || (switched_tab.is_none() && clicked != SWITCH && previous["expanded"] == true);

    let (read, show_update_notice, me) = tokio::try_join!(
        data::read(state, &grant),
        check_update_notice(state, install, &person),
        fetch_me(&state.pool, person.actor),
    )?;
    let fingerprint = cache::fingerprint(
        &read,
        &projects,
        default_project,
        &profile,
        show_update_notice,
    );
    let cache_key = cache::SnapshotKey {
        install_id: install.id,
        org_id: person.org,
        actor_id: person.actor,
        connection_id: person.connection,
        project_id: project.id,
    };
    cache::insert(
        cache_key,
        cache::HomeSnapshot {
            read: read.clone(),
            projects: projects.clone(),
            default_project,
            show_update_notice,
            profile: profile.clone(),
            me: me.clone(),
            computed_at: Instant::now(),
            fingerprint,
        },
    );

    let snoozed_rows = snoozed(install.id, user);
    let snapshot = read.snapshot.without_snoozed(&snoozed_rows);

    // An ask: typed, a suggestion, or "Ask about this" on a row.
    let action_ts = word(&action["action_ts"]).unwrap_or("0");
    let typed = word(&raw["view"]["state"]["values"][ASK_BLOCK][ASK]["value"]);
    let question = if clicked == ASK {
        word(&action["value"]).or(typed).map(str::to_owned)
    } else if clicked.starts_with(&format!("{SUGGEST}:")) {
        word(&action["value"]).map(str::to_owned)
    } else if let Some(key) = selected.strip_prefix("ask:").filter(|_| clicked == ROW) {
        Tab::ALL
            .iter()
            .flat_map(|t| t.rows(&snapshot))
            .find(|r| r.key == key)
            .map(|r| {
                format!(
                    "Tell me where \"{}\" stands and what it needs from me: {}",
                    r.title, r.url
                )
            })
    } else {
        None
    };
    if let Some(question) = &question {
        ask(
            state, install, user, &person, project.id, action_ts, question,
        )
        .await?;
    }

    Ok(render_view(
        state,
        install,
        user,
        &person,
        project,
        &projects,
        default_project,
        &snapshot,
        &read.merges,
        &profile,
        &me,
        show_update_notice,
        tab,
        expanded,
        question.as_deref(),
    )
    .await)
}

/// The one line under the tabs: how many, how old, and whether this is the DM project.
fn subtitle(
    tab: Tab,
    snapshot: &model::Snapshot,
    default: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let rows = tab.rows(snapshot);
    let n = rows.len();
    let line = match tab {
        Tab::Needs => match rows.iter().filter_map(|r| r.at).min() {
            Some(at) => format!("*{n}* waiting  ·  oldest *{}*", model::age(at, now)),
            None => format!("*{n}* waiting"),
        },
        Tab::Building => format!("*{n}* in flight across the project"),
        Tab::Shipped => format!(
            "*{n}* {} merged in the last {} days",
            if n == 1 { "thread" } else { "threads" },
            data::DAYS
        ),
        Tab::Mine => format!("*{n}* you own or joined"),
    };
    if default {
        format!("{line}  ·  your DM project")
    } else {
        line
    }
}

pub(super) fn project_menu(projects: &[project_routing::ProjectCandidate], current: Uuid) -> Value {
    let options = projects
        .iter()
        .filter(|p| p.id == current)
        .chain(projects.iter().filter(|p| p.id != current))
        .take(100)
        .map(|p| option(&p.name, &p.id.to_string()))
        .collect();
    select(SWITCH, options, Some(&current.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chat::Provider, system_mcp::events::tests as events};

    #[test]
    fn snooze_cache_is_bounded_per_user_and_globally() {
        let install = Uuid::new_v4();
        let mut all = Snoozes::new();
        let t0 = Instant::now();
        snooze_in(&mut all, install, "U1", "k1", t0, 2, 2);
        snooze_in(
            &mut all,
            install,
            "U1",
            "k2",
            t0 + Duration::from_secs(1),
            2,
            2,
        );
        snooze_in(
            &mut all,
            install,
            "U1",
            "k3",
            t0 + Duration::from_secs(2),
            2,
            2,
        );
        assert_eq!(all[&(install, "U1".into())].len(), 2);
        assert!(!all[&(install, "U1".into())].contains_key("k1"));

        snooze_in(
            &mut all,
            install,
            "U2",
            "k1",
            t0 + Duration::from_secs(3),
            2,
            2,
        );
        snooze_in(
            &mut all,
            install,
            "U3",
            "k1",
            t0 + Duration::from_secs(4),
            2,
            2,
        );
        assert_eq!(all.len(), 2);
        assert!(!all.contains_key(&(install, "U1".into())));

        // Reading snoozed for an unseen user does not insert an empty entry.
        let unseen = Uuid::new_v4();
        assert!(snoozed(unseen, "UNSEEN").is_empty());
        assert!(
            !SNOOZED
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&(unseen, "UNSEEN".into()))
        );
    }

    #[tokio::test]
    async fn send_aborts_on_hash_conflict_for_background_refresh_and_retries_for_clicks() {
        let install = Uuid::new_v4();
        let view = json!({"type":"home","blocks":[]});

        // Background refresh (`retry_on_hash_conflict = false`) aborts on hash_conflict.
        let mut bg_calls = 0usize;
        let bg = send_with(install, "U1", view.clone(), Some("H1"), false, |body| {
            bg_calls += 1;
            assert_eq!(body["hash"], "H1");
            async { Ok(json!({"ok": false, "error": "hash_conflict"})) }
        })
        .await
        .expect("background refresh should abort cleanly");
        assert_eq!(bg, None);
        assert_eq!(bg_calls, 1);

        // Interactive click (`retry_on_hash_conflict = true`) retries without hash and returns new hash.
        let mut click_calls = 0usize;
        let click = send_with(install, "U1", view, Some("H1"), true, |body| {
            click_calls += 1;
            let call = click_calls;
            async move {
                if call == 1 {
                    assert_eq!(body["hash"], "H1");
                    Ok(json!({"ok": false, "error": "hash_conflict"}))
                } else {
                    assert!(body.get("hash").is_none());
                    Ok(json!({"ok": true, "view": {"hash": "H2"}}))
                }
            }
        })
        .await
        .expect("interactive click should recover on hash_conflict");
        assert_eq!(click.as_deref(), Some("H2"));
        assert_eq!(click_calls, 2);
    }

    #[test]
    fn home_handles_suffixed_tab_and_suggestion_actions() {
        assert!(handles(&format!("{TAB}:building")));
        assert!(handles(&format!("{SUGGEST}:2")));
        assert!(handles(REVIEW) && handles(ROW) && handles(MORE) && handles(ASK));
        assert!(!handles("hamster_tabby"));
    }

    #[tokio::test]
    async fn generation_fencing_and_hash_conflict_abort_prevent_stale_tab_overwrite() {
        let install = Uuid::new_v4();
        let user = "U_FENCE";
        let fp1 = [1u8; 32];
        let fp2 = [2u8; 32];

        // Tab 1 click bumps generation to g1.
        let g1 = cache::bump_generation(install, user);
        assert_eq!(cache::current_generation(install, user), g1);

        // Unchanged fingerprint must NOT publish phase 2 (zero flicker).
        assert!(!should_publish_revalidation(
            g1,
            cache::current_generation(install, user),
            fp1,
            fp1
        ));

        // Changed fingerprint with matching generation IS eligible to publish.
        assert!(should_publish_revalidation(
            g1,
            cache::current_generation(install, user),
            fp1,
            fp2
        ));

        // User clicks Tab 2 before Tab 1's background revalidation finishes -> generation advances.
        let g2 = cache::bump_generation(install, user);
        assert!(g2 > g1);
        assert!(!should_publish_revalidation(
            g1,
            cache::current_generation(install, user),
            fp1,
            fp2
        ));

        // Even if a background phase 2 publish races past the generation check, passing phase1_hash
        // with retry_on_hash_conflict = false aborts cleanly on Slack hash_conflict without retrying.
        let mut calls = 0usize;
        let res = send_with(
            install,
            user,
            json!({"type":"home","blocks":[]}),
            Some("PHASE1_HASH"),
            false,
            |body| {
                calls += 1;
                assert_eq!(body["hash"], "PHASE1_HASH");
                async { Ok(json!({"ok": false, "error": "hash_conflict"})) }
            },
        )
        .await
        .expect("hash_conflict abort must not error");
        assert_eq!(res, None);
        assert_eq!(calls, 1);
    }

    fn candidate(name: &str) -> project_routing::ProjectCandidate {
        project_routing::ProjectCandidate {
            id: Uuid::new_v4(),
            name: name.into(),
            slug: name.to_lowercase(),
            description: None,
            repositories: Vec::new(),
            recent_threads: Vec::new(),
        }
    }

    /// The fullest Home: every tab full, the update card, a sent question, a team and images.
    fn crowded() -> model::Snapshot {
        use charts::Kind;
        use model::{Person, Primary, Row, Teammate};
        let now = chrono::Utc::now();
        let row = |tab: &str, i: usize, kind: Kind| {
            let mut r = Row::new(
                format!("{tab}:{i}"),
                kind,
                &format!("{tab} > row {i}"),
                "https://h.test/t".into(),
            );
            r.person = Some(Person {
                id: None,
                name: "Ava Stone".into(),
            });
            r.at = Some(now - chrono::Duration::hours(i as i64 + 1));
            r.facts = vec!["> quoted fact".into(), "checks 2/2".into()];
            r.primary = Some(Primary::Review);
            r.stage = Some(i % 4);
            r.evidence = 1;
            r.thread = Some(Uuid::new_v4());
            r.closable = Some(i.is_multiple_of(2));
            r
        };
        let many = |tab: &str, kind| (0..60).map(|i| row(tab, i, kind)).collect();
        model::Snapshot {
            needs: many("needs", Kind::Decision),
            building: many("building", Kind::Build),
            shipped: many("shipped", Kind::Shipped),
            mine: many("mine", Kind::Thread),
            team: (0..9)
                .map(|i| Teammate {
                    person: Person {
                        id: None,
                        name: format!("Mate {i}"),
                    },
                    building: i,
                    reviewing: 1,
                    shipped: 3,
                })
                .collect(),
            complete: true,
        }
    }

    fn page<'a>(
        snapshot: &'a model::Snapshot,
        projects: &'a [project_routing::ProjectCandidate],
        art: &'a blocks::Art,
        tab: Tab,
        expanded: bool,
    ) -> Page<'a> {
        Page {
            origin: "https://h.test",
            app_version: 1,
            connection: Uuid::nil(),
            project: &projects[0],
            projects,
            default_project: Some(projects[1].id),
            snapshot,
            profile: "balanced",
            show_update_notice: true,
            tab,
            expanded,
            question: Some("What > changed?"),
            pulse: Some(json!({"type":"image","slack_file":{"id":"FP"},"alt_text":"pulse"})),
            art,
            now: chrono::Utc::now(),
        }
    }

    #[test]
    fn every_tab_stays_under_slacks_block_limit_with_its_controls_and_footer() {
        let snapshot = crowded();
        let projects: Vec<_> = (0..120).map(|i| candidate(&format!("P{i}"))).collect();
        let art = blocks::Art {
            latest: Some(blocks::Preview {
                row: "needs:0".into(),
                file: "FE".into(),
                caption: "Evidence".into(),
            }),
            ..blocks::Art::default()
        };
        for tab in Tab::ALL {
            for expanded in [false, true] {
                let view = compose(&page(&snapshot, &projects, &art, tab, expanded));
                let all = view["blocks"].as_array().unwrap();
                // Slack's docs count the blocks inside a layout block too.
                let layouts = all.iter().filter(|b| b["type"] == "layout").count();
                let used = blocks::drawn(all).len() + layouts;
                assert!(used <= 100, "{tab:?} {expanded}: {used}");
                let text = view.to_string();
                assert!(text.len() <= blocks::VIEW_BYTES, "{tab:?} {expanded}");
                assert!(!text.contains("Updated "), "no time in the footer");
                assert_eq!(crate::chat::slack::markdown::find_quote_indent(&view), None);
                assert!(!text.contains("Chief"), "{tab:?}");
                // The pulse leads, then the tab bar with the project picker and menu.
                assert_eq!(all[0]["slack_file"]["id"], "FP");
                let tabs = all[1]["elements"].as_array().unwrap();
                assert_eq!(all[1]["block_id"], "hamster_home_tabs");
                assert_eq!(tabs[4]["action_id"], SWITCH);
                assert_eq!(tabs[5]["action_id"], MENU);
                assert!(text.contains("Make this my DM project"));
                // The footer is last and keeps the direct-message setting.
                let last = &blocks::drawn(all).pop().unwrap()["elements"][0];
                assert_eq!(last["action_id"], PROFILE);
                assert_eq!(last["initial_option"]["value"], "balanced");
                assert!(text.contains(ASK_BLOCK) && text.contains("Sent to Hamster"));
                assert!(text.contains("*TEAM*"));
                if tab == Tab::Needs {
                    // Needs you has its own layout, tested in its module: groups with headers.
                    assert!(all.iter().any(|b| b["type"] == "header"), "{expanded}");
                    continue;
                }
                let rows = blocks::drawn(all)
                    .into_iter()
                    .filter(|b| b["elements"][0]["action_id"] == REVIEW)
                    .count();
                let want = if expanded {
                    blocks::MOST
                } else {
                    blocks::FIRST
                };
                assert_eq!(rows, want, "{tab:?} {expanded}");
                assert_eq!(
                    all.iter().filter(|b| b["type"] == "divider").count(),
                    2,
                    "one under the update card, one above the ask box"
                );
                assert!(!all.iter().any(|b| b["type"] == "image" && b != &all[0]));
            }
        }
        // Needs you shows no evidence image: its rows say what each item is instead.
        let needs = compose(&page(&snapshot, &projects, &art, Tab::Needs, false)).to_string();
        assert!(!needs.contains("\"FE\""));
        let metadata: Value = serde_json::from_str(
            compose(&page(&snapshot, &projects, &art, Tab::Shipped, true))["private_metadata"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(metadata["tab"], "shipped");
        assert_eq!(metadata["expanded"], true);
        assert_eq!(metadata["project"], json!(projects[0].id));
    }

    /// One row of every kind, on every tab.
    fn every_kind() -> model::Snapshot {
        use charts::Kind;
        use model::{Primary, Row};
        let mut rows = Vec::new();
        for (key, kind, primary) in [
            ("d:1:2", Kind::Decision, Primary::Decide),
            ("q:1", Kind::Question, Primary::Link("Answer")),
            ("c:submission:1", Kind::Change, Primary::Review),
            ("t:1", Kind::Thread, Primary::Review),
            ("i:1", Kind::Message, Primary::Link(data::GIVE_ACCESS)),
            ("i:2", Kind::Message, Primary::Reply),
            ("i:3", Kind::Message, Primary::GotIt),
            ("m:1", Kind::Message, Primary::Reply),
            ("s:1", Kind::Shipped, Primary::Review),
        ] {
            let mut row = Row::new(key.into(), kind, key, "https://h.test/t".into());
            row.primary = Some(primary);
            row.closable = Some(false);
            row.head = Some("abc".into());
            row.can_reject = true;
            rows.push(row);
        }
        model::Snapshot {
            needs: rows.clone(),
            building: rows.clone(),
            shipped: rows.clone(),
            mine: rows,
            complete: true,
            ..model::Snapshot::default()
        }
    }

    #[test]
    fn every_view_in_a_menu_has_a_form_to_open_on_any_tab() {
        fn views(value: &Value, found: &mut Vec<String>) {
            for option in value["options"].as_array().into_iter().flatten() {
                if option["text"]["text"] == "View" {
                    found.push(option["value"].as_str().unwrap().to_owned());
                }
            }
            match value {
                Value::Array(items) => items.iter().for_each(|v| views(v, found)),
                Value::Object(fields) => fields.values().for_each(|v| views(v, found)),
                _ => {}
            }
        }
        let snapshot = every_kind();
        let projects = [candidate("System"), candidate("Platform")];
        let art = blocks::Art::default();
        for tab in Tab::ALL {
            let mut found = Vec::new();
            let view = compose(&page(&snapshot, &projects, &art, tab, true));
            views(&view["blocks"], &mut found);
            assert!(!found.is_empty(), "{tab:?}");
            for value in found {
                let key = value.strip_prefix("view:").unwrap();
                assert!(inbox::has_form(key), "{tab:?}: {value} opens no form");
            }
        }
    }

    /// Slack requires each option in a menu to have its own value.
    #[test]
    fn no_menu_for_an_older_slack_app_repeats_a_value_on_any_tab() {
        let snapshot = every_kind();
        let projects = [candidate("System"), candidate("Platform")];
        let art = blocks::Art::default();
        for tab in Tab::ALL {
            let view = compose(&page(&snapshot, &projects, &art, tab, true));
            let mut menus = 0;
            let all = view["blocks"].as_array().unwrap().iter();
            for block in all.filter(|b| b["label"] == blocks::ITEMS) {
                for item in block["fallback"].as_array().into_iter().flatten() {
                    let options = item["accessory"]["options"].as_array().unwrap();
                    let values: std::collections::HashSet<_> = options
                        .iter()
                        .map(|o| o["value"].as_str().unwrap())
                        .collect();
                    assert_eq!(values.len(), options.len(), "{tab:?}: {options:?}");
                    menus += 1;
                }
            }
            assert_eq!(menus, snapshot.needs.len(), "{tab:?}");
        }
    }

    #[test]
    fn every_line_ends_where_the_rows_end_and_keeps_its_control_in_an_older_app() {
        let mut snapshot = every_kind();
        snapshot.needs.last_mut().unwrap().older = true;
        let projects = [candidate("System"), candidate("Platform")];
        let art = blocks::Art::default();
        for tab in Tab::ALL {
            let view = compose(&page(&snapshot, &projects, &art, tab, false));
            let all = view["blocks"].as_array().unwrap();
            let mut controls = Vec::new();
            for block in all {
                assert!(block["accessory"].is_null(), "{tab:?}: {block}");
                if block["type"] != "layout" {
                    continue;
                }
                for row in block["rows"].as_array().unwrap() {
                    assert_eq!(row["items"][1]["horizontal_alignment"], "end");
                }
                if block["label"] == blocks::ITEMS {
                    continue;
                }
                let drawn = blocks::drawn(std::slice::from_ref(block));
                assert_eq!(drawn.len() + 1, blocks::LINE);
                let control = &drawn[1]["elements"][0];
                assert_eq!(
                    block["fallback"],
                    json!([{"type":"section","text":drawn[0]["text"],"accessory":control}])
                );
                controls.push(control["action_id"].as_str().unwrap());
            }
            let want = match tab {
                Tab::Needs => vec![needs::SEEN, MORE, PROFILE],
                _ => vec![PROFILE],
            };
            assert_eq!(controls, want, "{tab:?}");
        }
    }

    #[test]
    fn an_empty_home_is_short_and_says_so() {
        let snapshot = model::Snapshot {
            complete: true,
            ..model::Snapshot::default()
        };
        let projects = [candidate("System"), candidate("Platform")];
        let art = blocks::Art::default();
        let mut quiet = page(&snapshot, &projects, &art, Tab::Needs, false);
        quiet.show_update_notice = false;
        quiet.question = None;
        quiet.pulse = None;
        quiet.default_project = Some(projects[0].id);
        let view = compose(&quiet);
        let all = view["blocks"].as_array().unwrap();
        let text = view.to_string();
        assert!(text.contains("caught up") && text.contains("your DM project"));
        assert!(!text.contains("Make this my DM project"));
        assert!(!text.contains("*TEAM*"));
        assert_eq!(all[0]["block_id"], "hamster_home_tabs");
        // Tabs, scope line, empty line, divider, ask box and suggestions, footer.
        assert_eq!(all.len(), 7, "{view}");
    }

    #[test]
    fn the_scope_line_counts_and_ages_the_tab() {
        let snapshot = crowded();
        let now = chrono::Utc::now();
        let needs = subtitle(Tab::Needs, &snapshot, true, now);
        assert!(
            needs.starts_with("*60* waiting  ·  oldest *2 d*"),
            "{needs}"
        );
        assert!(needs.ends_with("your DM project"));
        assert_eq!(
            subtitle(Tab::Mine, &snapshot, false, now),
            "*60* you own or joined"
        );
    }

    #[test]
    fn a_home_without_images_keeps_every_other_block() {
        let view = json!({"blocks":[
            {"type":"image","slack_file":{"id":"F1"},"alt_text":"pulse"},
            {"type":"context","elements":[{"type":"image","slack_file":{"id":"F2"},"alt_text":"Ava"},{"type":"mrkdwn","text":"Ava"}]},
            {"type":"section","text":{"type":"plain_text","text":"row"}}]});
        let stripped = without_images(view);
        assert_eq!(stripped["blocks"].as_array().unwrap().len(), 2);
        assert_eq!(
            stripped["blocks"][0]["elements"].as_array().unwrap().len(),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*"]
    async fn postgres_home_filters_by_member_and_only_the_owner_can_submit_once()
    -> anyhow::Result<()> {
        // The Slack endpoint and sealed credentials are process-wide.
        const CHILD: &str = "STUDIO_SLACK_HOME_CHILD";
        let name = "chat::slack::views::home::tests::postgres_home_filters_by_member_and_only_the_owner_can_submit_once";
        if std::env::var(CHILD).as_deref() != Ok(name) {
            let result = tokio::process::Command::new(std::env::current_exe()?)
                .args([name, "--exact", "--ignored", "--nocapture"])
                .env(CHILD, name)
                .env(
                    "STUDIO_SECRETS_KEYS",
                    "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                )
                .output()
                .await?;
            anyhow::ensure!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return Ok(());
        }
        studio_db::test_util::isolated("home_views", check_home).await
    }

    async fn check_home(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        // SAFETY: isolated database tests run in a separate process.
        unsafe {
            std::env::set_var(
                "STUDIO_SLACK_API_URL",
                format!("http://{}", listener.local_addr()?),
            )
        };
        let (published, mut views) = tokio::sync::mpsc::unbounded_channel();
        let stub = axum::Router::new()
            .route(
                "/chat.postMessage",
                axum::routing::post(|| async {
                    Json(json!({"ok":true,"channel":"D1","ts":"1.0"}))
                }),
            )
            .route(
                "/views.publish",
                axum::routing::post(move |body: String| async move {
                    published.send(body).unwrap();
                    Json(json!({"ok":true}))
                }),
            );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, stub).await;
        });

        use crate::variables::sealed;
        sealed::register(&pool);
        let state = events::state_for(pool.clone()).await?;
        let (owner, editor) = events::decider_and_editor(&state).await?;
        let install = Install {
            id: Uuid::new_v4(),
            provider: Provider::Slack,
            token: "unused".into(),
            app_user_id: "BOT".into(),
            app_version: crate::chat::slack::MANIFEST_VERSION,
            managed: true,
        };
        let token = sealed::store(install.id, Uuid::new_v4(), "unused").await?;
        let secret = sealed::store(install.id, Uuid::new_v4(), "signing-test").await?;
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id,verification_reference,app_version)
                VALUES($1,$2,'slack','T1','BOT',$4,$3,$5,$6)").bind(install.id).bind(owner.org_id).bind(owner.project_id)
                .bind(token).bind(secret).bind(install.app_version).execute(&pool).await?;
        for (user, grant) in [("U1", &owner), ("U2", &editor)] {
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(Uuid::new_v4()).bind(install.id).bind(user).bind(grant.actor_id).bind(grant.id).execute(&pool).await?;
        }
        let global = load(
            &state,
            &install,
            "U1",
            GLOBAL,
            &json!({"team":{"id":"T1"},"type":"shortcut"}),
        )
        .await?;
        assert_eq!(global["callback_id"], FORM);
        assert!(global.to_string().contains("Propose a change"));
        let thread = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query(
            "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Personal work','Brief')",
        )
        .bind(thread)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
        )
        .bind(thread)
        .bind(owner.actor_id)
        .execute(&pool)
        .await?;
        let doc = events::propose(&state, &editor, "dashboard", "Use a private dashboard").await?;
        events::knowledge(
            &state,
            &owner,
            "knowledge.attach",
            json!({"threadId":thread,"documentId":doc}),
        )
        .await?;
        // Acknowledge the signed event, warm Chief and publish the personal view.
        // A 200 response alone would miss a premature return after prewarming.
        use tower::ServiceExt;
        let body = json!({"type":"event_callback","team_id":"T1","event_id":"EvHome",
            "event":{"type":"app_home_opened","user":"U1","tab":"home","view":{"hash":"old"}}})
        .to_string();
        let at = chrono::Utc::now().timestamp().to_string();
        let signature =
            crate::chat::slack::verify::sign(b"signing-test", &at, body.as_bytes()).unwrap();
        let request =
            axum::http::Request::post(format!("/api/v1/chat/slack/events/{}", owner.org_id))
                .header("x-slack-request-timestamp", at)
                .header("x-slack-signature", signature)
                .body(axum::body::Body::from(body))?;
        let response = crate::chat::ingress::router()
            .with_state(state.clone())
            .oneshot(request)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let published = tokio::time::timeout(std::time::Duration::from_secs(5), views.recv())
            .await?
            .expect("published Home");
        // The Slack adapter form-encodes the call with a JSON view field.
        let fields: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(published.as_bytes())
                .into_owned()
                .collect();
        assert_eq!(fields["user_id"], "U1");
        assert_eq!(fields["hash"], "old");
        let home: Value = serde_json::from_str(&fields["view"])?;
        let event = json!({"team":"T1","action":OVERVIEW});
        let other = build(&state, &install, "U2", &event).await?;
        // Personal work is on the owner's own tab; the editor never sees it or a decision.
        let mine = build(&state, &install, "U1", &json!({"team":"T1","action":format!("{TAB}:mine"),
            "raw":{"view":home.clone(),"actions":[{"action_id":format!("{TAB}:mine"),"value":"mine"}]}})).await?;
        assert!(mine.to_string().contains("Personal work"), "{mine}");
        assert!(
            !build(
                &state,
                &install,
                "U2",
                &json!({"team":"T1","action":format!("{TAB}:mine")})
            )
            .await?
            .to_string()
            .contains("Personal work")
        );
        assert!(!other.to_string().contains("Use a private dashboard"));
        // Needs you now opens the decision form directly, with the project in the value.
        let decide = super::super::REVIEW;
        let decision_key = |view: &Value| {
            blocks::drawn(view["blocks"].as_array().unwrap())
                .into_iter()
                .flat_map(|b| b["elements"].as_array().into_iter().flatten())
                .find(|e| e["action_id"] == decide)
                .and_then(|e| e["value"].as_str())
                .unwrap_or_else(|| panic!("owner's decision row: {view}"))
                .to_owned()
        };
        let key = decision_key(&home);
        let prefix = format!("{}:{doc}:", owner.project_id);
        let revision = key
            .strip_prefix(&prefix)
            .expect("owner's project and proposal");
        // The separate Home review action remains read-only.
        let raw = json!({"team":{"id":"T1"},"view":home,"actions":[{"action_id":REVIEW,
            "value":format!("d:{doc}:{revision}")}]});
        let read_only = load(&state, &install, "U1", REVIEW, &raw).await?;
        assert!(
            read_only.to_string().contains("Use a private dashboard"),
            "{read_only}"
        );
        assert!(
            read_only.to_string().contains("Open in Hamster") && read_only.get("submit").is_none()
        );
        assert!(load(&state, &install, "U2", REVIEW, &raw).await.is_err());
        let raw =
            json!({"team":{"id":"T1"},"view":home,"actions":[{"action_id":decide,"value":key}]});
        let mut view = load(&state, &install, "U1", decide, &raw).await?;
        assert!(view.to_string().contains("Use a private dashboard"));
        assert!(load(&state, &install, "U2", decide, &raw).await.is_err());
        let prompt = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,conversation_id,message_ts)
                         VALUES($1,$2,'U1','proposal',$3,$4,'D1','1.0')")
            .bind(prompt).bind(install.id).bind(doc).bind(revision).execute(&pool).await?;
        let mut card = json!({"team":{"id":"T1"},"channel":{"id":"D1"},"message":{"ts":"1.0"},
                "actions":[{"value":format!("{prompt}:{revision}")}]});
        let review_card = load(&state, &install, "U1", CARD, &card).await?;
        assert!(review_card.to_string().contains("Accept & build"));
        card["message"]["ts"] = json!("2.0");
        assert!(load(&state, &install, "U1", CARD, &card).await.is_err());
        view["id"] = json!("V1");
        view["state"] = json!({"values":{"choice":{"choice":{"selected_option":{"value":"reject"}}},
                "reason":{"reason":{"value":"Too many clicks"}}}});
        assert_eq!(
            enqueue(&state, install.id, "U2", &view).await?.status(),
            StatusCode::UNAUTHORIZED
        );
        for _ in 0..2 {
            assert_eq!(
                enqueue(&state, install.id, "U1", &view).await?.status(),
                StatusCode::OK
            );
        }
        let queued: Vec<Value> = sqlx::query_scalar("SELECT envelope FROM chat_events")
            .fetch_all(&pool)
            .await?;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0]["fields"]["reason"], "Too many clicks");
        let revision = &queued[0]["form"]["request"]["Decide"]["revision"];
        events::knowledge(&state,&editor,"knowledge.revise",json!({
                "id":doc, "revision":revision, "operationId":"edit-home",
                "content":"---\ntype: Decision\ntitle: New dashboard\nsupabuild:\n  status: proposed\n---\nA new choice.\n"
            })).await?;
        assert!(submit(&state, &install, "view:V1", &queued[0]).await?);
        let receipts: i64 =
            sqlx::query_scalar("SELECT count(*) FROM knowledge_file_acceptances WHERE file_id=$1")
                .bind(doc)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            receipts, 0,
            "A stale form cannot reject the revision that replaced it"
        );
        let current = build(&state, &install, "U1", &event).await?;
        let key = decision_key(&current);
        assert!(key.starts_with(&prefix));
        let raw =
            json!({"team":{"id":"T1"},"view":current,"actions":[{"action_id":decide,"value":key}]});
        let mut revised = load(&state, &install, "U1", decide, &raw).await?;
        assert!(
            revised.to_string().contains("Use a private dashboard"),
            "{revised}"
        );
        assert!(revised.to_string().contains("A new choice."));
        revised["id"] = json!("V2");
        revised["state"] = view["state"].clone();
        enqueue(&state, install.id, "U1", &revised).await?;
        let current: Value =
            sqlx::query_scalar("SELECT envelope FROM chat_events WHERE event_id='view:V2'")
                .fetch_one(&pool)
                .await?;
        assert!(submit(&state, &install, "view:V2", &current).await?);
        let receipt: (Uuid, String, String) = sqlx::query_as(
            "SELECT actor_id,action,rationale FROM knowledge_file_acceptances WHERE file_id=$1",
        )
        .bind(doc)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            receipt,
            (owner.actor_id, "reject".into(), "Too many clicks".into())
        );
        sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE external_user_id='U1'")
            .execute(&pool)
            .await?;
        assert!(!submit(&state, &install, "view:V1", &queued[0]).await?);
        assert!(build(&state, &install, "U1", &event).await.is_err());
        server.abort();
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_home_update_card_admin_only_and_managed_only() -> anyhow::Result<()> {
        studio_db::test_util::isolated("home_update_card", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let (owner, editor) = events::decider_and_editor(&state).await?;
            let install_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id,app_id,app_version) \
                 VALUES($1,$2,'slack','T1','BOT','tok',$3,'A_HOME',13)",
            )
            .bind(install_id)
            .bind(owner.org_id)
            .bind(owner.project_id)
            .execute(&pool)
            .await?;
            for (user, grant) in [("U1", &owner), ("U2", &editor)] {
                sqlx::query(
                    "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
                     VALUES($1,$2,$3,$4,$5)",
                )
                .bind(Uuid::new_v4())
                .bind(install_id)
                .bind(user)
                .bind(grant.actor_id)
                .bind(grant.id)
                .execute(&pool)
                .await?;
            }

            let event = json!({"team":"T1","action":OVERVIEW});
            let outdated_managed = Install {
                id: install_id,
                provider: Provider::Slack,
                token: "unused".into(),
                app_user_id: "BOT".into(),
                app_version: 13,
                managed: true,
            };

            // Org admin on outdated managed install sees compact update card right after top actions.
            let admin_view = build(&state, &outdated_managed, "U1", &event).await?;
            let admin_blocks = admin_view["blocks"].as_array().unwrap();
            assert!(admin_blocks.len() < 100);
            // The pulse image is absent when uploads fail, so find the card after the tabs.
            let tabs = admin_blocks
                .iter()
                .position(|b| b["block_id"] == "hamster_home_tabs")
                .expect("tabs");
            let admin_blocks = &admin_blocks[tabs..];
            assert_eq!(
                crate::chat::slack::markdown::find_quote_indent(&admin_view),
                None
            );
            assert!(
                admin_blocks[1]["elements"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("Hamster Slack app · v"),
                "{admin_view}"
            );
            assert!(
                admin_blocks[2]["text"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("*Update available*"),
                "{admin_view}"
            );
            assert_eq!(
                admin_blocks[3]["elements"][0]["action_id"],
                crate::chat::slack::update_notice::UPDATE_ACTION_ID
            );
            assert_eq!(admin_blocks[4]["type"], "divider");
            assert!(!admin_view.to_string().contains("Chief"));

            // Non-admin sees zero update blocks.
            let member_view = build(&state, &outdated_managed, "U2", &event).await?;
            assert!(
                !member_view
                    .to_string()
                    .contains(crate::chat::slack::update_notice::UPDATE_ACTION_ID)
            );

            // Manual install (managed = false): org admin sees zero update blocks.
            let outdated_manual = Install {
                managed: false,
                ..outdated_managed
            };
            let manual_view = build(&state, &outdated_manual, "U1", &event).await?;
            assert!(
                !manual_view
                    .to_string()
                    .contains(crate::chat::slack::update_notice::UPDATE_ACTION_ID)
            );

            // Up-to-date managed install: org admin sees zero update blocks.
            let current_managed = Install {
                app_version: crate::chat::slack::MANIFEST_VERSION,
                managed: true,
                ..outdated_manual
            };
            let current_view = build(&state, &current_managed, "U1", &event).await?;
            assert!(
                !current_view
                    .to_string()
                    .contains(crate::chat::slack::update_notice::UPDATE_ACTION_ID)
            );
            Ok(())
        })
        .await
    }
}
