//! Rebuild from live, member-scoped records on open, on every click and when something the
//! member follows changes. Home leads with a pulse image drawn for this person and project,
//! then one tab of rows at a time (Needs you, Building, Shipped, My threads), an ask box and
//! who is on what. Images are uploaded to Slack and named as `slack_file`, because Slack
//! cannot fetch from a private instance.
mod art;
pub(super) mod blocks;
mod canvas;
mod charts;
mod data;
mod images;
mod model;
pub(super) mod refresh;
pub(super) mod review;

use super::*;
use crate::{chat::prompts, system_mcp::events::updates};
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
    ) || key.starts_with(&format!("{TAB}:"))
        || key.starts_with(&format!("{SUGGEST}:"))
}

/// Blocks Home can add after the list: the divider, the ask box with its suggestions and
/// sent line, the team strip, the direct-message setting and the updated line.
const LIST_FOOTER: usize = 12;

/// A snoozed row stays off Home until this long after the click.
const SNOOZE: Duration = Duration::from_secs(24 * 3600);
/// Snoozed row keys and when each was snoozed, per install and Slack user.
type Snoozes = HashMap<(Uuid, String), HashMap<String, Instant>>;
static SNOOZED: LazyLock<Mutex<Snoozes>> = LazyLock::new(Mutex::default);

fn snoozed(install: Uuid, user: &str) -> HashSet<String> {
    let mut all = SNOOZED.lock().unwrap_or_else(|p| p.into_inner());
    let mine = all.entry((install, user.to_owned())).or_default();
    mine.retain(|_, until| until.elapsed() < SNOOZE);
    mine.keys().cloned().collect()
}

fn snooze(install: Uuid, user: &str, key: &str) {
    SNOOZED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry((install, user.to_owned()))
        .or_default()
        .insert(key.to_owned(), Instant::now());
}

pub(super) async fn publish(
    state: &AppState,
    install: &Install,
    user: &str,
    event: &Value,
) -> AppResult<()> {
    let action = word(&event["action"]).unwrap_or(OVERVIEW);
    // Opening a link already happened in the member's browser; nothing to redraw.
    let choice = word(&event["raw"]["actions"][0]["selected_option"]["value"]).unwrap_or("");
    if action == OPEN || (action == ROW && choice.starts_with("open:")) {
        return Ok(());
    }
    let view = match build(state, install, user, event).await {
        Ok(view) => view,
        Err(error) => {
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
    };
    let hash = word(&event["raw"]["view"]["hash"]).map(str::to_owned);
    send(install, user, view.clone(), hash.as_deref()).await?;
    if let (Some(team), Some(metadata)) = (word(&event["team"]), word(&view["private_metadata"])) {
        refresh::remember(install.id, user, team, metadata);
    }
    Ok(())
}

/// `views.publish`, waiting briefly for just-uploaded images to become usable. If Slack still
/// refuses them, Home is published without images rather than not at all.
async fn send(install: &Install, user: &str, view: Value, hash: Option<&str>) -> AppResult<()> {
    let body = |view: &Value| {
        let mut body = json!({"user_id":user,"view":view});
        if let Some(hash) = hash {
            body["hash"] = json!(hash);
        }
        body
    };
    let mut last = String::new();
    for attempt in 0..4u64 {
        let answer = api::request(&install.token, "views.publish", body(&view)).await?;
        if answer["ok"] == true {
            return Ok(());
        }
        last = format!(
            "{} {}",
            answer["error"], answer["response_metadata"]["messages"]
        );
        if answer["error"] == "hash_conflict" {
            // A newer Home is already showing: publish this one over it.
            return Box::pin(send(install, user, view, None)).await;
        }
        if !last.contains("slack_file")
            && !last.contains("invalid_blocks")
            && !last.contains("downloading image")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(700 * (attempt + 1))).await;
    }
    tracing::warn!(reason = %cut(&last, 400), "Slack Home published without images");
    images::forget(install.id);
    let answer = api::request(&install.token, "views.publish", body(&without_images(view))).await?;
    if answer["ok"] != true {
        return Err(AppError::Unavailable(format!(
            "Slack refused views.publish ({}).",
            answer["error"]
        )));
    }
    Ok(())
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
    let mut default_project = person.project;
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
        default_project = target;
    }
    let requested = if clicked == SWITCH {
        selected.parse().ok()
    } else if make_default.is_some() || clicked == SET_DEFAULT_PROJECT {
        Some(default_project)
    } else if id(&previous["connection"]) == Some(person.connection) {
        id(&previous["project"])
    } else {
        None
    };
    let project = projects
        .iter()
        .find(|p| p.id == requested.unwrap_or(default_project))
        .or_else(|| projects.first())
        .ok_or(AppError::Forbidden)?;
    let grant = grant(state, install.id, user, project.id, person.connection).await?;

    // Close or reopen a thread from its menu.
    if clicked == ROW || clicked == THREAD_ACTION {
        let action_ts = word(&action["action_ts"]).unwrap_or("0");
        for (verb, capability) in [("close", "threads.close"), ("reopen", "threads.reopen")] {
            let Some(thread) = selected
                .strip_prefix(&format!("{verb}:"))
                .map(|rest| rest.trim_start_matches("t:"))
                .and_then(|t| t.parse::<Uuid>().ok())
            else {
                continue;
            };
            let mut args = json!({"threadId":thread,"operationId":format!("slack-home-{verb}-{thread}-{action_ts}")});
            if verb == "close" {
                args["reason"] = json!("finished");
                args["note"] = json!("Closed from Slack Home.");
            } else {
                args["reason"] = json!("Reopened from Slack Home.");
            }
            match worker::run(state, &grant, capability, args).await {
                Ok(_) | Err(AppError::Conflict(_)) => {}
                Err(error) => return Err(error),
            }
        }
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
        choice.to_owned()
    } else {
        updates::effective_slack(&state.pool, person.org, person.actor, person.dm).await?
    };

    let switched_tab = clicked
        .strip_prefix(&format!("{TAB}:"))
        .and_then(Tab::parse);
    let tab = switched_tab
        .or_else(|| metadata(&previous, "tab").as_deref().and_then(Tab::parse))
        .unwrap_or(Tab::Needs);
    let expanded = clicked == MORE
        || (switched_tab.is_none() && clicked != SWITCH && previous["expanded"] == true);

    let personal = personal_threads(state, &grant).await?;
    let check_update_admin =
        install.managed && install.app_version < super::super::MANIFEST_VERSION;
    let snoozed_rows = snoozed(install.id, user);
    let (read, show_update_notice) =
        tokio::try_join!(data::read(state, &grant, &personal, &snoozed_rows), async {
            if !check_update_admin {
                return Ok(false);
            }
            Ok(state
                .authz
                .check(person.actor, person.org, person.org, "manage_org")
                .await
                .is_ok())
        },)?;
    let snapshot = &read.snapshot;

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
            .flat_map(|t| t.rows(snapshot))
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

    let slack = art::profile(install, user).await;
    let me: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(person.actor)
        .fetch_optional(&state.pool)
        .await?;
    let me = me.unwrap_or_else(|| "You".to_owned());
    let first = me.split_whitespace().next().unwrap_or(&me).to_owned();
    let header = art::Header {
        project: &project.name,
        person: &first,
        offset: slack.offset,
    };
    let shown = &tab.rows(snapshot)[..tab.rows(snapshot).len().min(if expanded {
        blocks::MOST
    } else {
        blocks::FIRST
    })];
    let (pulse, chart, mut pictures, previews) = tokio::join!(
        art::pulse(install, &header, snapshot, &read.merges),
        art::tab_chart(install, tab, snapshot, &read.merges, slack.offset),
        art::art(state, install, snapshot),
        art::previews(state, install, &grant, shown),
    );
    pictures.previews = previews;

    let mut blocks = Vec::new();
    blocks.extend(pulse);
    let mut controls = blocks::tabs(snapshot, tab);
    if projects.len() > 1 {
        controls.push(project_menu(&projects, project.id));
    }
    let mut menu = vec![json!({"text":plain("Refresh"),"value":"refresh"})];
    if project.id != default_project && projects.len() > 1 {
        menu.push(json!({"text":plain("Make this my DM project"),"value":format!("default:{}", project.id)}));
    }
    menu.push(
        json!({"text":plain("Open Hamster"),"value":"open:hamster","url":state.config.origin()}),
    );
    controls.push(json!({"type":"overflow","action_id":MENU,"options":menu}));
    blocks.push(json!({"type":"actions","block_id":"hamster_home_tabs","elements":controls}));
    // An org admin on an outdated managed install sees the update card under the tabs.
    if show_update_notice {
        blocks.extend(super::super::update_notice::home_blocks(
            state.config.origin(),
            install.app_version,
            super::super::MANIFEST_VERSION,
        ));
    }
    blocks.push(json!({"type":"context","elements":[{"type":"mrkdwn","text":subtitle(tab, snapshot, project.id == default_project)}]}));
    blocks.extend(chart);
    let now = chrono::Utc::now();
    let rows = tab.rows(snapshot);
    // Leave room for the fixed blocks around the list (Slack allows 100).
    let room = 100usize.saturating_sub(LIST_FOOTER + blocks.len());
    blocks.extend(blocks::list(
        rows,
        expanded,
        &pictures,
        now,
        tab,
        snapshot.complete,
        room,
    ));
    blocks.push(json!({"type":"divider"}));
    blocks.extend(blocks::ask(&project.name, question.as_deref()));
    blocks.extend(blocks::team(&snapshot.team, &pictures));
    let levels = vec![
        option("All updates", "all"),
        option("Balanced", "balanced"),
        option("Off", "none"),
    ];
    blocks.push(json!({"type":"divider"}));
    blocks.push(json!({"type":"section","text":plain("Direct messages"),"accessory":select(PROFILE,levels,Some(&profile))}));
    let at = (now + chrono::Duration::seconds(i64::from(slack.offset))).format("%H:%M");
    blocks.push(json!({"type":"context","elements":[{"type":"mrkdwn","text":format!("Updated {at}  ·  redraws when your work changes")}]}));
    blocks.truncate(100);
    Ok(json!({"type":"home","blocks":blocks,"private_metadata":
        json!({"project":project.id,"connection":person.connection,"tab":tab.key(),"expanded":expanded}).to_string()}))
}

fn subtitle(tab: Tab, snapshot: &model::Snapshot, default: bool) -> String {
    let now = chrono::Utc::now();
    let rows = tab.rows(snapshot);
    let line = match tab {
        Tab::Needs => match rows.iter().filter_map(|r| r.at).min() {
            Some(at) => format!(
                "*Needs you*  ·  {} waiting, the oldest for {}",
                rows.len(),
                model::age(at, now)
            ),
            None => format!("*Needs you*  ·  {} waiting", rows.len()),
        },
        Tab::Building => format!("*Building*  ·  {} in flight across the project", rows.len()),
        Tab::Shipped => format!(
            "*Shipped*  ·  {} {} merged in the last {} days",
            rows.len(),
            if rows.len() == 1 { "thread" } else { "threads" },
            data::DAYS
        ),
        Tab::Mine => format!("*My threads*  ·  {} you own or joined", rows.len()),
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

/// Select the member's own readable threads before the limit. Use the same
/// repeatable-read snapshot and source-aware activity projection as Studio.
async fn personal_threads(state: &AppState, grant: &Grant) -> AppResult<Vec<Value>> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let rows:Vec<(Uuid,bool)> = sqlx::query_as(
        "WITH mine AS MATERIALIZED (
            SELECT r.id,r.updated_at, EXISTS(SELECT 1 FROM audit_events e
                WHERE e.org_id=$1 AND e.actor_id=$2 AND e.resource_id=r.id AND e.action='local_session'
                AND e.created_at>now()-make_interval(days=>$4)) AS joined
            FROM resources r JOIN workspace_thread_members m ON m.thread_id=r.id AND m.user_id=$2
            WHERE r.org_id=$1 AND r.project_id=$3
        ) SELECT id,joined FROM mine WHERE id IN (
            SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT id FROM mine),'read') allowed(id)
        ) ORDER BY updated_at DESC,id LIMIT 60")
        .bind(grant.org_id).bind(grant.actor_id).bind(grant.project_id)
        .bind(crate::workspace::overlap::ACTIVE_DAYS).fetch_all(&mut *tx).await?;
    let ids: Vec<_> = rows.iter().map(|r| r.0).collect();
    let mut summaries =
        crate::workspace::summaries_in_tx(state, &mut tx, grant.actor_id, &ids).await?;
    tx.commit().await?;
    crate::team_work::status::add_to_summaries(state, grant.actor_id, &mut summaries).await;
    for thread in &mut summaries {
        thread["joinedLocally"] = json!(
            rows.iter()
                .any(|(thread_id, joined)| *joined && Some(*thread_id) == id(&thread["id"]))
        );
    }
    Ok(summaries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chat::Provider, system_mcp::events::tests as events};

    #[test]
    fn home_handles_suffixed_tab_and_suggestion_actions() {
        assert!(handles(&format!("{TAB}:building")));
        assert!(handles(&format!("{SUGGEST}:2")));
        assert!(handles(REVIEW) && handles(ROW) && handles(MORE) && handles(ASK));
        assert!(!handles("hamster_tabby"));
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
            project_id: Some(owner.project_id),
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
        let key = home["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default())
            .find(|e| e["action_id"] == REVIEW)
            .and_then(|e| e["value"].as_str().map(str::to_owned))
            .expect("owner's decision row");
        // Home's own Review is read-only and ends in Open in Hamster.
        let raw =
            json!({"team":{"id":"T1"},"view":home,"actions":[{"action_id":REVIEW,"value":key}]});
        let read_only = load(&state, &install, "U1", REVIEW, &raw).await?;
        assert!(
            read_only.to_string().contains("Use a private dashboard"),
            "{read_only}"
        );
        assert!(
            read_only.to_string().contains("Open in Hamster") && read_only.get("submit").is_none()
        );
        assert!(load(&state, &install, "U2", REVIEW, &raw).await.is_err());
        // The decision card's form (from a direct message) still decides.
        let parts: Vec<&str> = key.split(':').collect();
        let decide = super::super::REVIEW;
        let raw = json!({"team":{"id":"T1"},"view":home,"actions":[{"action_id":decide,
            "value":format!("{}:{}:{}", owner.project_id, parts[1], parts[2])}]});
        let mut view = load(&state, &install, "U1", decide, &raw).await?;
        assert!(view.to_string().contains("Use a private dashboard"));
        assert!(load(&state, &install, "U2", decide, &raw).await.is_err());
        let prompt = Uuid::new_v4();
        let revision = parts[2];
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
        let key = current["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default())
            .filter(|e| e["action_id"] == REVIEW)
            .filter_map(|e| e["value"].as_str().map(str::to_owned))
            .find(|key| key.starts_with("d:"))
            .unwrap_or_else(|| panic!("new decision: {current}"));
        let parts: Vec<&str> = key.split(':').collect();
        let raw = json!({"team":{"id":"T1"},"view":current,"actions":[{"action_id":decide,
            "value":format!("{}:{}:{}", owner.project_id, parts[1], parts[2])}]});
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
                project_id: Some(owner.project_id),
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
                admin_blocks[1]["text"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("Hamster Slack app update available"),
                "{admin_view}"
            );
            assert_eq!(
                admin_blocks[2]["elements"][0]["action_id"],
                crate::chat::slack::update_notice::UPDATE_ACTION_ID
            );
            assert_eq!(admin_blocks[3]["type"], "divider");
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
