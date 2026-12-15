//! Rebuild from live, member-scoped records on open, refresh and navigation.
//! Tasks filters current work here. Slack's scheduled agent tasks are unrelated.
use super::*;
use crate::{
    chat::prompts,
    system_mcp::{events::updates, links},
};

pub(super) const OVERVIEW: &str = "hamster_overview";
pub(super) const TASKS: &str = "hamster_tasks";
pub(super) const SWITCH: &str = "hamster_project";
pub(super) const SET_DEFAULT_PROJECT: &str = "hamster_default_project";
pub(super) const THREAD_ACTION: &str = "hamster_thread_action";
pub(super) const PROFILE: &str = "hamster_profile";

pub(super) async fn publish(
    state: &AppState,
    install: &Install,
    user: &str,
    event: &Value,
) -> AppResult<()> {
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
    let mut body = json!({"user_id":user,"view":view});
    if let Some(hash) = word(&event["raw"]["view"]["hash"]) {
        body["hash"] = json!(hash);
    }
    api::call(&install.token, "views.publish", body).await?;
    Ok(())
}

async fn build(state: &AppState, install: &Install, user: &str, event: &Value) -> AppResult<Value> {
    let person = member(
        state,
        install.id,
        user,
        word(&event["team"]).ok_or(AppError::Forbidden)?,
    )
    .await?;
    let projects = project_routing::readable_rows(state, person.actor, person.org, None).await?;
    let raw = &event["raw"];
    let action = &raw["actions"][0];
    let selected = &action["selected_option"]["value"];
    let previous = word(&raw["view"]["private_metadata"])
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    if raw["view"]["type"] == "home" && id(&previous["connection"]) != Some(person.connection) {
        return Err(AppError::Unauthorized);
    }
    let mut default_project = person.project;
    if event["action"] == SET_DEFAULT_PROJECT {
        let target = id(&action["value"]).ok_or(AppError::Forbidden)?;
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
    let requested = if event["action"] == SWITCH {
        id(selected)
    } else if event["action"] == SET_DEFAULT_PROJECT {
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
    if event["action"] == THREAD_ACTION
        && let Some(choice) = word(selected)
    {
        let action_ts = word(&action["action_ts"]).unwrap_or("0");
        if let Some(thread_str) = choice.strip_prefix("close:") {
            let thread_id: Uuid = thread_str.parse().map_err(|_| AppError::Forbidden)?;
            let op_id = format!("slack-home-close-{thread_id}-{action_ts}");
            match worker::run(
                state,
                &grant,
                "threads.close",
                json!({
                    "threadId": thread_id,
                    "operationId": op_id,
                    "reason": "finished",
                    "note": "Closed from Slack Home."
                }),
            )
            .await
            {
                Ok(_) | Err(AppError::Conflict(_)) => {}
                Err(error) => return Err(error),
            }
        } else if let Some(thread_str) = choice.strip_prefix("reopen:") {
            let thread_id: Uuid = thread_str.parse().map_err(|_| AppError::Forbidden)?;
            let op_id = format!("slack-home-reopen-{thread_id}-{action_ts}");
            match worker::run(
                state,
                &grant,
                "threads.reopen",
                json!({
                    "threadId": thread_id,
                    "operationId": op_id,
                    "reason": "Reopened from Slack Home."
                }),
            )
            .await
            {
                Ok(_) | Err(AppError::Conflict(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    let profile = if event["action"] == PROFILE {
        let choice = word(selected)
            .filter(|c| matches!(*c, "all" | "balanced" | "none"))
            .ok_or(AppError::Forbidden)?;
        prompts::set_slack_profile(&state.pool, install.id, user, choice)
            .await?
            .ok_or(AppError::Unauthorized)?;
        choice.to_owned()
    } else {
        updates::effective_slack(&state.pool, person.org, person.actor, person.dm).await?
    };
    let tasks =
        event["action"] == TASKS || (event["action"] != OVERVIEW && previous["tasks"] == true);
    let check_update_admin =
        install.managed && install.app_version < super::super::MANIFEST_VERSION;
    let (threads, decisions, show_update_notice) = tokio::try_join!(
        personal_threads(state, &grant),
        worker::run(
            state,
            &grant,
            "collaboration.decisions",
            json!({"group":"mine","limit":30})
        ),
        async {
            if !check_update_admin {
                return Ok(false);
            }
            Ok(state
                .authz
                .check(person.actor, person.org, person.org, "manage_org")
                .await
                .is_ok())
        },
    )?;
    let mut controls = vec![
        button(
            if tasks { "Overview" } else { "Tasks" },
            if tasks { OVERVIEW } else { TASKS },
            "view",
        ),
        button("Refresh", if tasks { TASKS } else { OVERVIEW }, "refresh"),
        button("Ask Hamster", GLOBAL, &project.id.to_string()),
    ];
    if projects.len() > 1 {
        controls.insert(0, project_menu(&projects, project.id));
        if project.id != default_project {
            controls.push(button(
                "Set as default DM project",
                SET_DEFAULT_PROJECT,
                &project.id.to_string(),
            ));
        }
    }
    let mut blocks = vec![
        header(&format!(
            "{} · {}",
            cut(&project.name, 100),
            if tasks { "Tasks" } else { "Overview" }
        )),
        json!({"type":"actions","elements":controls}),
    ];
    if show_update_notice {
        blocks.extend(super::super::update_notice::home_blocks(
            state.config.origin(),
            install.app_version,
            super::super::MANIFEST_VERSION,
        ));
    }
    if project.id == default_project {
        blocks.push(json!({"type":"context","elements":[plain("Default DM project")]}));
    }
    blocks.extend(work(
        state.config.origin(),
        project.id,
        &threads,
        &decisions,
        tasks,
    ));
    let levels = vec![
        option("All updates", "all"),
        option("Balanced", "balanced"),
        option("Off", "none"),
    ];
    blocks.push(json!({"type":"divider"}));
    blocks.push(json!({"type":"section","text":plain("Direct messages"),"accessory":select(PROFILE,levels,Some(&profile))}));
    Ok(json!({"type":"home","blocks":blocks,"private_metadata":
        json!({"project":project.id,"connection":person.connection,"tasks":tasks}).to_string()}))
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

fn header(title: &str) -> Value {
    json!({"type":"header","text":plain(title)})
}

fn group(blocks: &mut Vec<Value>, name: &str, rows: Vec<Value>, limit: usize, empty: &str) {
    blocks.push(header(name));
    if rows.is_empty() {
        blocks.push(json!({"type":"context","elements":[plain(empty)]}));
    } else {
        let more = rows.len().saturating_sub(limit);
        blocks.extend(rows.into_iter().take(limit));
        if more > 0 {
            blocks.push(section(&format!("{more} more in Hamster.")));
        }
    }
}

fn open(url: String) -> Value {
    json!({"type":"button","action_id":"open_link","text":plain("Open"),"url":url})
}

fn thread_accessory(origin: &str, key: &str, can_close: bool, closed: bool) -> Value {
    let url = links::thread(origin, key);
    if !can_close {
        return open(url);
    }
    let (label, value) = if closed {
        ("Reopen thread", format!("reopen:{key}"))
    } else {
        ("Close thread", format!("close:{key}"))
    };
    json!({
        "type": "overflow",
        "action_id": THREAD_ACTION,
        "options": [
            {"text": plain("Open in Hamster"), "value": format!("open:{key}"), "url": url},
            {"text": plain(label), "value": value},
        ]
    })
}

fn work(
    origin: &str,
    project: Uuid,
    threads: &[Value],
    decisions: &Value,
    tasks: bool,
) -> Vec<Value> {
    let mut needs = Vec::new();
    for item in decisions["mine"]["items"].as_array().into_iter().flatten() {
        let Some(title) = word(&item["title"]) else {
            continue;
        };
        let mut row = section(title);
        if item["kind"] == "decision" && item["standing"] == "proposed" {
            let (Some(doc), Some(revision)) = (id(&item["id"]), id(&item["revision"])) else {
                continue;
            };
            row["accessory"] = if item["canDecide"] == true {
                button(
                    "Review & decide",
                    REVIEW,
                    &format!("{project}:{doc}:{revision}"),
                )
            } else {
                open(links::document(origin, project, &doc.to_string()))
            };
        } else if item["kind"] == "question" && item["state"] == "pending" {
            // The first line is the prompt. Keep choices and background in
            // the answering surface so one question cannot bury other work.
            row = section(&cut(title.lines().next().unwrap_or(title), 200));
            if let Some(thread) = word(&item["threadId"]) {
                row["accessory"] = open(links::thread(origin, thread));
            } else if let Some(url) = word(&item["studioUrl"]) {
                row["accessory"] = open(url.to_owned());
            }
        } else {
            continue;
        }
        needs.push(row);
    }
    let mut builds = Vec::new();
    let mut recent = Vec::new();
    let mut done = Vec::new();
    for thread in threads {
        let (Some(key), Some(title)) = (word(&thread["id"]), word(&thread["title"])) else {
            continue;
        };
        let kind = word(&thread["teamWork"]["activity"]["kind"]);
        let status = word(&thread["stage"]).unwrap_or("Open");
        let derived = &thread["teamWork"]["attention"]["status"];
        let closed = word(&derived["key"]) == Some("closed");
        let closed_label = match word(&derived["detail"]) {
            Some(detail) if !detail.eq_ignore_ascii_case("closed") => format!("Closed · {detail}"),
            _ => "Closed".to_owned(),
        };
        let (list, label): (&mut Vec<Value>, String) = match kind {
            Some("active") if !closed => (&mut builds, "Cloud · Running".into()),
            Some("starting") if !closed => (&mut builds, "Cloud · Starting".into()),
            Some("queued") if !closed => (&mut builds, "Cloud · Queued".into()),
            None if !closed && thread["joinedLocally"] == true && thread["state"] == "Working" => {
                (&mut builds, "Local session · In progress".into())
            }
            _ if closed => (&mut done, closed_label),
            _ if thread["state"] == "Done" => (&mut done, status.into()),
            _ if thread["state"] == "Needs you" => (&mut needs, status.into()),
            _ => (&mut recent, status.into()),
        };
        let can_close = thread["closure"]["canClose"] == true;
        let mut row = section(&format!("{}\n{label}", cut(title, 200)));
        row["accessory"] = thread_accessory(origin, key, can_close, closed);
        list.push(row);
    }
    let limit = if tasks { 30 } else { 6 };
    let mut blocks = Vec::new();
    group(
        &mut blocks,
        "Needs you",
        needs,
        limit,
        if decisions["mine"]["complete"] == true {
            "You're caught up."
        } else {
            "Some items are unavailable. Check Hamster for the latest updates."
        },
    );
    group(
        &mut blocks,
        "Builds in flight",
        builds,
        limit,
        "No active builds.",
    );
    if !tasks {
        group(
            &mut blocks,
            "Your threads",
            recent,
            6,
            "No other open threads.",
        );
        if !done.is_empty() {
            group(&mut blocks, "Recently completed", done, 3, "");
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chat::Provider, system_mcp::events::tests as events};

    #[test]
    fn tasks_keep_running_builds_and_decisions_within_slacks_view_limit() {
        let project = Uuid::new_v4();
        let questions = json!({"mine":{"items":[{"title":"Which heading?\nAnswers: One · Two","kind":"question","state":"pending"}]}});
        let summary = work("https://example.test", project, &[], &questions, true);
        assert_eq!(summary[1]["text"]["text"], "Which heading?");
        let threads = vec![
            json!({"id":Uuid::new_v4(),"title":"Ship it","teamWork":{"activity":{"kind":"active"}}});
            90
        ];
        let decisions = json!({"mine":{"items":vec![json!({"id":Uuid::new_v4(),"kind":"decision","standing":"proposed","title":"Approve","canDecide":true,"revision":Uuid::new_v4()});60]}});
        let tasks = work("https://example.test", project, &threads, &decisions, true);
        assert!(tasks.len() < 90);
        let output = json!(tasks).to_string();
        assert!(output.contains("Review & decide") && output.contains("Cloud · Running"));
        assert!(!output.contains("Recently completed"));
    }

    #[test]
    fn thread_rows_show_close_and_reopen_overflow_when_permitted() {
        let project = Uuid::new_v4();
        let open_id = Uuid::new_v4();
        let closed_id = Uuid::new_v4();
        let readonly_id = Uuid::new_v4();
        let threads = vec![
            json!({"id": open_id, "title": "Open owned", "stage": "Open", "state": "Open", "closure": {"canClose": true}}),
            json!({"id": closed_id, "title": "Closed owned", "stage": "Open", "state": "Open", "teamWork": {"attention": {"status": {"key": "closed", "detail": "Finished"}}}, "closure": {"canClose": true}}),
            json!({"id": readonly_id, "title": "Readonly thread", "stage": "Open", "state": "Open", "closure": {"canClose": false}}),
        ];
        let decisions = json!({"mine": {"items": [], "complete": true}});
        let blocks = work("https://example.test", project, &threads, &decisions, false);
        let find_row = |title: &str| {
            blocks
                .iter()
                .find(|b| {
                    b["type"] == "section"
                        && b["text"]["text"]
                            .as_str()
                            .is_some_and(|t| t.starts_with(title))
                })
                .expect(title)
        };
        let open_row = find_row("Open owned");
        assert_eq!(open_row["accessory"]["type"], "overflow");
        assert_eq!(open_row["accessory"]["action_id"], THREAD_ACTION);
        assert_eq!(
            open_row["accessory"]["options"][0]["text"]["text"],
            "Open in Hamster"
        );
        assert_eq!(
            open_row["accessory"]["options"][1]["text"]["text"],
            "Close thread"
        );
        assert_eq!(
            open_row["accessory"]["options"][1]["value"],
            format!("close:{open_id}")
        );

        let closed_row = find_row("Closed owned");
        assert!(
            closed_row["text"]["text"]
                .as_str()
                .unwrap()
                .contains("Closed · Finished")
        );
        assert_eq!(closed_row["accessory"]["type"], "overflow");
        assert_eq!(
            closed_row["accessory"]["options"][1]["text"]["text"],
            "Reopen thread"
        );
        assert_eq!(
            closed_row["accessory"]["options"][1]["value"],
            format!("reopen:{closed_id}")
        );

        let readonly_row = find_row("Readonly thread");
        assert_eq!(readonly_row["accessory"]["type"], "button");
        assert_eq!(readonly_row["accessory"]["text"]["text"], "Open");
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
        assert!(home.to_string().contains("Personal work"), "{home}");
        assert!(!other.to_string().contains("Personal work"));
        assert!(!other.to_string().contains(REVIEW));
        let review = home["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["accessory"]["action_id"] == REVIEW)
            .expect("owner's decision");
        let raw = json!({"team":{"id":"T1"},"view":home,"actions":[review["accessory"]]});
        let mut view = load(&state, &install, "U1", REVIEW, &raw).await?;
        assert!(view.to_string().contains("Use a private dashboard"));
        assert!(load(&state, &install, "U2", REVIEW, &raw).await.is_err());
        let prompt = Uuid::new_v4();
        let revision = review["accessory"]["value"]
            .as_str()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap();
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
        let action = current["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["accessory"]["action_id"] == REVIEW)
            .expect("new decision");
        let raw = json!({"team":{"id":"T1"},"view":current,"actions":[action["accessory"]]});
        let mut revised = load(&state, &install, "U1", REVIEW, &raw).await?;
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
            assert_eq!(
                crate::chat::slack::markdown::find_quote_indent(&admin_view),
                None
            );
            assert!(
                admin_blocks[2]["text"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("Hamster Slack app update available"),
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
