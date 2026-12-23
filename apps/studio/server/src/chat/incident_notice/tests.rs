use super::*;
use crate::agent_access::Grant;
use crate::system_mcp::events::tests as events;

mod delivery;

#[test]
fn only_product_production_incidents_count() {
    assert!(is_production("product", "production"));
    assert!(is_production("product", " Prod "));
    assert!(!is_production("product", "staging"));
    assert!(!is_production("product", "development"));
    assert!(!is_production("platform", "production"));
}

#[test]
fn an_error_type_reads_as_words_for_a_service_with_a_route() {
    let failed = |error_type: &str| {
        json!({"service": "jobs", "kind": "service.error",
        "evidence": {"product": {"errors": [{"error_type": error_type, "message": "secret row 42"}]}}})
    };
    let routed = |error_type: &str| what_failed(true, &failed(error_type));
    assert_eq!(
        routed("workspace_setup_failed"),
        "Workspace setup failed in `jobs` (production)"
    );
    assert_eq!(
        routed("storage_reading_overdue"),
        "Storage reading overdue in `jobs` (production)"
    );
    // Any other form stays a name in a code span, and so does every name without a route.
    assert_eq!(
        routed("<!channel> now_failed"),
        "`<!channel> now_failed` in `jobs` (production)"
    );
    assert_eq!(routed("KeyError"), "`KeyError` in `jobs` (production)");
    assert_eq!(
        what_failed(false, &failed("workspace_setup_failed")),
        "`workspace_setup_failed` in `jobs` (production)"
    );
    // A failure without an error type.
    let unnamed = json!({"service": "jobs", "kind": "service.error"});
    assert_eq!(what_failed(true, &unnamed), "Errors in `jobs` (production)");
}

#[test]
fn the_card_names_what_failed_without_messages_or_traces() {
    let http = json!({"service": "checkout", "kind": "service.http_5xx",
        "evidence": {"product": {"route": "/pay", "errors": [{"error_type": "Timeout", "trace_id": "abc123"}]}}});
    assert_eq!(
        what_failed(false, &http),
        "HTTP 5xx on `/pay` in `checkout` (production)"
    );
    let log = json!({"service": "api", "kind": "service.error_log",
        "evidence": {"product": {"route": "worker", "errors": [{"error_type": "KeyError", "message": "secret row 42"}]}}});
    let text = what_failed(false, &log);
    assert_eq!(text, "`KeyError` in `api` (production)");
    assert!(!text.contains("secret"));
    let long = json!({"service": "x".repeat(300), "kind": "service.http_5xx", "evidence": {"product": {"route": "/r"}}});
    assert!(what_failed(false, &long).chars().count() < 140);
}

#[test]
fn the_guide_names_exactly_the_enabled_destinations() {
    let settings = "[Settings → Telemetry](https://h/#settings/projects/p/telemetry)";
    let signals = "[Signals](https://h/#signals)";
    let guide = |names: &[&str], channel: Option<&str>, named: bool| {
        let told = Told {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            channel: channel.map(str::to_owned),
            routes: vec![],
        };
        guide_line(&told, named, settings, signals)
    };
    let both = guide(&["Ana", "Ben"], Some("ops"), true);
    assert!(
        both.contains("I will DM Ana and Ben and post in #ops."),
        "{both}"
    );
    let dm = guide(&["Ana", "Ben", "Cy"], None, true);
    assert!(dm.contains("I will DM Ana, Ben and Cy."), "{dm}");
    assert!(!dm.contains("post in"), "{dm}");
    let channel = guide(&[], Some("ops"), true);
    assert!(
        channel.contains("I will post in #ops.") && !channel.contains("DM"),
        "{channel}"
    );
    let nobody = guide(&[], None, true);
    assert!(
        nobody.contains("nobody gets them now") && nobody.contains(signals),
        "{nobody}"
    );
    // Where others read it: how many, and no name.
    let shared = guide(&["Ana", "Ben"], Some("ops"), false);
    assert!(
        shared.contains("I will send a direct message to 2 people and post in the project's incident channel. Change"),
        "{shared}"
    );
    assert_eq!(guide(&[], None, false), nobody);
    for line in [both, dm, channel, nobody, shared] {
        assert!(line.contains(settings), "{line}");
        assert!(!line.contains("Today nobody is messaged"));
        assert!(!line.contains("Chief"));
    }
}

#[test]
fn the_guide_names_whom_each_service_with_its_own_alerts_tells() {
    let settings = "[Settings → Telemetry](https://h/#settings/projects/p/telemetry)";
    let signals = "[Signals](https://h/#signals)";
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let own = |service: &str, people: &[&str], channel: bool| routes::Reached {
        service: service.into(),
        people: names(people),
        channel,
    };
    let routes = [
        own("jobs", &["Bo"], true),
        own("billing", &["Bo", "Cy"], false),
        own("setup`s", &[], false),
    ];
    let told = |people: &[&str], channel: Option<&str>, routes: &[routes::Reached]| Told {
        names: names(people),
        channel: channel.map(str::to_owned),
        routes: routes.to_vec(),
    };
    let all = told(&["Ana"], Some("ops"), &routes);
    let line = guide_line(&all, true, settings, signals);
    for part in [
        "When one opens, I will DM Ana and post in #ops. Some services have their own alerts instead: ",
        "for `jobs` I will DM Bo and post in #ops; for `billing` I will DM Bo and Cy; for `setupˋs` nobody gets an alert now.",
        settings,
    ] {
        assert!(line.contains(part), "{line}");
    }
    // Where others read it: how many for each service too, and no name of a person or channel.
    let shared = guide_line(&all, false, settings, signals);
    for part in [
        "When one opens, I will send a direct message to 1 person and post in the project's incident channel. Some services have their own alerts instead: ",
        "for `jobs` I will send a direct message to 1 person and post in the project's incident channel; for `billing` I will send a direct message to 2 people; for `setupˋs` nobody gets an alert now.",
        settings,
    ] {
        assert!(shared.contains(part), "{shared}");
    }
    for name in ["Ana", "Bo", "Cy", "ops"] {
        assert!(!shared.contains(name), "{name}: {shared}");
    }
    // Only the services with their own alerts tell someone.
    let only = guide_line(&told(&[], None, &routes[1..2]), true, settings, signals);
    assert!(
        only.contains("When one opens, nobody gets an alert, and you see it on [Signals]"),
        "{only}"
    );
    assert!(
        only.contains("for `billing` I will DM Bo and Cy."),
        "{only}"
    );
    let many: Vec<_> = (0..7)
        .map(|n| own(&format!("s{n}"), &["Bo"], false))
        .collect();
    let line = guide_line(&told(&[], None, &many), true, settings, signals);
    assert!(
        line.contains("for `s4` I will DM Bo, and 2 more services have their own."),
        "{line}"
    );
    assert!(!line.contains("s5"), "{line}");
}

#[test]
fn the_card_links_settings_and_opens_the_incident() {
    let project = Uuid::from_u128(1);
    let facts = Facts {
        incident: Uuid::from_u128(2),
        service: "checkout".into(),
        project_name: "Shop".into(),
        what: "HTTP 5xx on /pay in checkout (production)".into(),
        opened_at: None,
    };
    let one = [facts.incident.to_string()];
    let detail = dm_detail(
        "https://h",
        project,
        &facts,
        &one,
        std::slice::from_ref(&facts.what),
    );
    let blocks = crate::chat::slack::prompt_card_blocks(
        &detail["card"],
        Uuid::nil(),
        &[],
        detail["link"].as_str().unwrap(),
    );
    let text = serde_json::to_string(&blocks).unwrap();
    assert!(text.contains("Open incident"), "{text}");
    assert!(
        text.contains(&format!(
            "https://h/projects/{project}/incidents/{}",
            facts.incident
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "<https://h/#settings/projects/{project}/telemetry|Settings → Telemetry>"
        )),
        "{text}"
    );
    assert!(!text.contains("Chief"));
    let whats = [
        "`KeyError` in `api` (production)".into(),
        facts.what.clone(),
    ];
    let ids = ["a", "b"].map(String::from);
    let two = dm_detail("https://h", project, &facts, &ids, &whats);
    assert_eq!(two["card"]["title"], "2 production incidents opened");
    assert_eq!(two["card"]["open"], "Open incidents");
    let list = format!("• {}\n• `KeyError` in `api` (production)", facts.what);
    assert_eq!(two["card"]["quote"], list.as_str());
    // An older app version shows the text instead of the card.
    assert!(two["text"].as_str().unwrap().ends_with(&list), "{two}");
}

#[test]
fn a_shared_message_names_ten_failures_newest_first_and_counts_the_others() {
    let failures: Vec<String> = (1..=12).map(|n| format!("`E{n}` in `api`")).collect();
    let newest_first = || failures.iter().rev().map(String::as_str);
    let list = named(newest_first(), 12);
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(lines.len(), 11, "{list}");
    assert_eq!(
        (lines[0], lines[9]),
        ("• `E12` in `api`", "• `E3` in `api`")
    );
    assert_eq!(lines[10], "and 2 others");
    // A failure that repeats takes one line, where it last happened, and hides no other.
    let repeats = std::iter::repeat_n("`Loud` in `api`", 30).chain(["`Rare` in `api`"]);
    assert_eq!(
        named(repeats, 31),
        "• `Loud` in `api`: 30 incidents\n• `Rare` in `api`"
    );
    // An older version stored an incident without its name: it is counted.
    assert_eq!(
        named(["`New` in `api`"], 2),
        "• `New` in `api`\nand 1 other"
    );

    // The longest names still fit in Slack's section, the count of the others too.
    let name = |n: usize| format!("`{n:02}{}`", "x".repeat(VALUE_MAX - 2));
    let long: Vec<String> = (0..40)
        .map(|n| format!("{} in {} (production)", name(n), name(n)))
        .collect();
    let rows: Vec<(Uuid, Value)> = long
        .iter()
        .map(|what| (Uuid::new_v4(), json!({"what": what, "projectName": "Shop"})))
        .collect();
    let (card, ..) = channel::card("https://h", Uuid::nil(), &rows, false);
    let blocks = crate::chat::slack::prompt_card_blocks(&card, Uuid::nil(), &[], "https://h");
    let section = blocks.iter().find(|b| b["type"] == "section").unwrap();
    let text = section["text"]["text"].as_str().unwrap();
    assert!(
        text.starts_with("*40 production incidents opened*\n• `00"),
        "{text}"
    );
    assert!(
        text.ends_with("and 30 others") && text.chars().count() <= 3000,
        "{text}"
    );
}

// --- database ---

fn incident(id: Uuid, environment: &str) -> Value {
    json!({"id": id.to_string(), "scope": "product", "environment": environment, "status": "open",
        "service": "checkout", "kind": "service.http_5xx", "opened_at": "2026-12-22T10:00:00Z",
        "evidence": {"product": {"route": "/pay"}}})
}

/// Whether an incident DM may go to this person now.
async fn may_dm(pool: &PgPool, install: Uuid, user: &str, project: Uuid) -> AppResult<bool> {
    still_told(pool, install, user, project, &json!({"incidents": []})).await
}

async fn install(pool: &PgPool, org: Uuid, project: Uuid) -> anyhow::Result<Uuid> {
    let install = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
        .bind(install).bind(org).bind(project).execute(pool).await?;
    Ok(install)
}

async fn link(pool: &PgPool, install: Uuid, user: &str, grant: &Grant) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4()).bind(install).bind(user).bind(grant.actor_id).bind(grant.id).execute(pool).await?;
    Ok(())
}

/// A member with a live connection and no role on the project.
async fn outsider(pool: &PgPool, of: &Grant) -> anyhow::Result<Grant> {
    let actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outsider')")
        .bind(actor)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(of.org_id)
        .bind(actor)
        .execute(pool)
        .await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Out',$5,now()+interval '1 hour')")
        .bind(id).bind(actor).bind(of.org_id).bind(of.project_id).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    Ok(Grant {
        id,
        actor_id: actor,
        org_id: of.org_id,
        project_id: of.project_id,
        client_id: "other".into(),
    })
}

/// An application `who` created (the Set it up change owns `telemetry_applications`).
async fn application(
    pool: &PgPool,
    project: Uuid,
    who: &Grant,
    environment: &str,
    revoked: bool,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO telemetry_applications(credential_id,project_id,environment,created_by,revoked_at) VALUES($1,$2,$3,$4,CASE WHEN $5 THEN now() END)")
        .bind(Uuid::new_v4()).bind(project).bind(environment).bind(who.actor_id).bind(revoked).execute(pool).await?;
    Ok(())
}

/// Notice rows by Slack user: (user, incidents told, state).
async fn notices(pool: &PgPool) -> anyhow::Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT external_user_id, jsonb_array_length(detail->'incidents')::bigint FROM chat_prompts \
         WHERE kind='notice' AND detail ? 'incidents' ORDER BY external_user_id,created_at",
    )
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_production_incidents_dm_each_chosen_person_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_notice_dm", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        // Owner: org admin who also added the app. Editor: reads the project, added an app.
        let (owner, editor) = events::decider_and_editor(&state).await?;
        let (org, project) = (owner.org_id, owner.project_id);
        let stranger = outsider(&pool, &owner).await?;
        let unlinked = outsider(&pool, &owner).await?;
        let app = install(&pool, org, project).await?;
        link(&pool, app, "UOWNER", &owner).await?;
        link(&pool, app, "UEDITOR", &editor).await?;
        link(&pool, app, "USTRANGER", &stranger).await?;
        for adder in [&owner, &editor, &stranger, &unlinked] {
            application(&pool, project, adder, "production", false).await?;
        }
        // A development app's creator, and a revoked production app's creator, are not told.
        let dev = outsider(&pool, &owner).await?;
        application(&pool, project, &dev, "development", false).await?;
        link(&pool, app, "UDEV", &dev).await?;
        let revoked = outsider(&pool, &owner).await?;
        application(&pool, project, &revoked, "Production", true).await?;
        link(&pool, app, "UREVOKED", &revoked).await?;

        let first = Uuid::new_v4();
        notify(&state, org, project, &incident(first, "production")).await?;
        // The same incident read again (a second pass or a second pod) is not told again.
        notify(&state, org, project, &incident(first, "production")).await?;
        // Admin who is also an adder: one DM. No DM without read, without a link, or for dev.
        assert_eq!(notices(&pool).await?, [("UEDITOR".into(), 1), ("UOWNER".into(), 1)]);

        // A second incident within ten minutes updates the same DM with the count, also after
        // the DM was posted: the row holds more incidents than its message shows.
        sqlx::query("UPDATE chat_prompts SET conversation_id='D1',message_ts='1.1' WHERE kind='notice'").execute(&pool).await?;
        notify(&state, org, project, &incident(Uuid::new_v4(), "production")).await?;
        assert_eq!(notices(&pool).await?, [("UEDITOR".into(), 2), ("UOWNER".into(), 2)]);
        let due: Vec<(String, Value)> = sqlx::query_as("SELECT state,detail FROM chat_prompts WHERE kind='notice'").fetch_all(&pool).await?;
        for (state, detail) in due {
            assert_eq!(state, "open");
            assert_eq!((held(&detail), detail.get("count")), (Some(2), None));
            assert!(detail["card"]["title"].as_str().unwrap().starts_with("2 production incidents opened"));
        }
        // The setup guide names exactly these people.
        let mut names = recipient_names(&pool, org, project).await?;
        names.sort();
        assert_eq!(names, ["Decider", "Editor"]);

        // Not production: nothing.
        notify(&state, org, project, &incident(Uuid::new_v4(), "staging")).await?;
        let mut platform = incident(Uuid::new_v4(), "production");
        platform["scope"] = json!("platform");
        notify(&state, org, project, &platform).await?;
        // An opened incident that already recovered is still told (the reader skips recovery
        // events; it does not judge the status).
        let mut recovered = incident(Uuid::new_v4(), "production");
        recovered["status"] = json!("recovered");
        sqlx::query("UPDATE chat_prompts SET created_at=now()-interval '11 minutes'").execute(&pool).await?;
        notify(&state, org, project, &recovered).await?;
        assert_eq!(
            notices(&pool).await?,
            [("UEDITOR".into(), 2), ("UEDITOR".into(), 1), ("UOWNER".into(), 2), ("UOWNER".into(), 1)]
        );

        // Post time: the adder box off removes the editor, not the admin.
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,notify_adders) VALUES($1,false)")
            .bind(project).execute(&pool).await?;
        assert!(!may_dm(&pool, app, "UEDITOR", project).await?);
        assert!(may_dm(&pool, app, "UOWNER", project).await?);
        assert_eq!(recipient_names(&pool, org, project).await?, ["Decider"]);
        // Admins off too: nobody.
        sqlx::query("UPDATE telemetry_incident_destinations SET notify_admins=false WHERE project_id=$1")
            .bind(project).execute(&pool).await?;
        assert!(!may_dm(&pool, app, "UOWNER", project).await?);
        // An archived project tells nobody.
        sqlx::query("UPDATE telemetry_incident_destinations SET notify_admins=true WHERE project_id=$1")
            .bind(project).execute(&pool).await?;
        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1").bind(project).execute(&pool).await?;
        assert!(!may_dm(&pool, app, "UOWNER", project).await?);
        let before = notices(&pool).await?.len();
        notify(&state, org, project, &incident(Uuid::new_v4(), "production")).await?;
        assert_eq!(notices(&pool).await?.len(), before);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_chosen_channel_gets_one_post_per_incident_and_bucket() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_notice_channel", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let (owner, _) = events::decider_and_editor(&state).await?;
        let (org, project) = (owner.org_id, owner.project_id);
        let app = install(&pool, org, project).await?;
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,notify_admins,notify_adders) VALUES($1,false,false)")
            .bind(project).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C1','ops')")
            .bind(app).bind(project).execute(&pool).await?;
        let rows = || async {
            sqlx::query_as::<_, (String, String)>("SELECT target_id::text,state FROM chat_channel_posts ORDER BY created_at")
                .fetch_all(&pool)
                .await
        };
        let first = Uuid::new_v4();
        notify(&state, org, project, &incident(first, "production")).await?;
        notify(&state, org, project, &incident(first, "prod")).await?;
        assert_eq!(rows().await?, [(first.to_string(), "open".into())]);
        // Stored facts are the cleaned summary only.
        let detail: Value = sqlx::query_scalar("SELECT detail FROM chat_channel_posts").fetch_one(&pool).await?;
        assert_eq!(detail["what"], "HTTP 5xx on `/pay` in `checkout` (production)");
        // A second incident in the bucket joins the first: one card, updated with the count.
        // Once posted, a second incident in the bucket joins it and marks it for a count update.
        sqlx::query("UPDATE chat_channel_posts SET state='posted',message_ts='1.1'").execute(&pool).await?;
        let second = Uuid::new_v4();
        notify(&state, org, project, &incident(second, "production")).await?;
        assert_eq!(rows().await?, [(first.to_string(), "posted".into()), (second.to_string(), "joined".into())]);
        let size: Value = sqlx::query_scalar("SELECT detail->'size' FROM chat_channel_posts WHERE target_id=$1")
            .bind(first).fetch_one(&pool).await?;
        assert_eq!(size, json!(2));
        // The guide names the live channel, and not a stopped one.
        assert_eq!(channel(&pool, project).await?.live().map(|(_, c)| c.name), Some(Some("ops".into())));
        // No DMs: both boxes are off.
        assert!(notices(&pool).await?.is_empty());
        // A stopped channel gets nothing more.
        sqlx::query("UPDATE chat_project_channels SET stopped_at=now()").execute(&pool).await?;
        assert!(channel(&pool, project).await?.live().is_none());
        notify(&state, org, project, &incident(Uuid::new_v4(), "production")).await?;
        // Development incidents never post.
        sqlx::query("UPDATE chat_project_channels SET stopped_at=NULL").execute(&pool).await?;
        notify(&state, org, project, &incident(Uuid::new_v4(), "development")).await?;
        assert_eq!(rows().await?.len(), 2);
        // Old rows are pruned, a waiting one too.
        sqlx::query("UPDATE chat_channel_posts SET created_at=now()-interval '31 days',state=CASE WHEN target_id=$1 THEN 'open' ELSE state END").bind(first).execute(&pool).await?;
        assert_eq!(prune(&pool).await?, 2);
        assert!(rows().await?.is_empty());
        Ok(())
    })
    .await
}

#[test]
fn a_restricted_channel_card_names_nothing_but_the_link() {
    let (project, incident) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let row = |what: &str| (incident, json!({"what": what, "projectName": "Shop"}));
    let rows = [
        "HTTP 5xx on /pay in checkout (production)",
        "Errors in jobs (production)",
    ]
    .map(row);
    let (card, text, link) = channel::card("https://h", project, &rows[..1], true);
    let shown = format!("{card}{text}");
    assert!(
        !shown.contains("/pay") && !shown.contains("checkout") && !shown.contains("Shop"),
        "{shown}"
    );
    assert!(link.ends_with(&format!("/incidents/{incident}")));
    let (card, text, _) = channel::card("https://h", project, &rows, true);
    let shown = format!("{card}{text}");
    assert!(shown.contains("2 production incidents opened"), "{shown}");
    assert!(
        !shown.contains("checkout") && !shown.contains("jobs"),
        "{shown}"
    );
    let (card, _, link) = channel::card("https://h", project, &rows, false);
    assert_eq!(card["title"], "2 production incidents opened");
    assert_eq!(
        card["quote"],
        "• HTTP 5xx on /pay in checkout (production)\n• Errors in jobs (production)"
    );
    assert_eq!(card["open"], "Open incidents");
    assert!(!link.contains("/incidents/"));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_hand_off_notice_is_skipped_only_for_people_told() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_notice_handoff", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let (owner, _) = events::decider_and_editor(&state).await?;
        let (org, project) = (owner.org_id, owner.project_id);
        let app = install(&pool, org, project).await?;
        link(&pool, app, "UOWNER", &owner).await?;
        let (told, thread) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
            .bind(thread).bind(org).bind(project).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Incident','Brief','building')")
            .bind(thread).execute(&pool).await?;
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,incident_id,title,reference,thread_id) VALUES($1,$2,$3,'incident','incident',$4,'t','{}',$5)")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(told).bind(thread).execute(&pool).await?;
        let event = json!({"name": "thread.updated", "data": {"change": "started", "threadId": thread}});
        assert!(!already_told(&pool, app, "UOWNER", &event).await?);
        notify(&state, org, project, &incident(told, "production")).await?;
        assert!(already_told(&pool, app, "UOWNER", &event).await?);
        assert!(!already_told(&pool, app, "UOTHER", &event).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_route_replaces_the_usual_destinations_for_its_service() -> anyhow::Result<()> {
    studio_db::test_util::isolated("incident_notice_routes", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        // Both would be told without a route: an admin, and a member who added the application.
        let (owner, editor) = events::decider_and_editor(&state).await?;
        let (org, project) = (owner.org_id, owner.project_id);
        let app = install(&pool, org, project).await?;
        link(&pool, app, "UOWNER", &owner).await?;
        link(&pool, app, "UEDITOR", &editor).await?;
        application(&pool, project, &editor, "production", false).await?;
        sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C1','ops')")
            .bind(app).bind(project).execute(&pool).await?;
        let route = |people: &[Uuid]| json!([{"service": "checkout", "people": people, "channel": false}]);
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,routes) VALUES($1,$2)")
            .bind(project).bind(route(&[editor.actor_id])).execute(&pool).await?;
        let posts = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM chat_channel_posts").fetch_one(&pool).await
        };
        notify(&state, org, project, &incident(Uuid::new_v4(), "production")).await?;
        assert_eq!(notices(&pool).await?, [("UEDITOR".into(), 1)]);
        assert_eq!(posts().await?, 0);

        // Another service keeps the usual destinations, in a message of its own.
        let mut other = incident(Uuid::new_v4(), "production");
        other["service"] = json!("search");
        notify(&state, org, project, &other).await?;
        assert_eq!(notices(&pool).await?, [("UEDITOR".into(), 1), ("UEDITOR".into(), 1), ("UOWNER".into(), 1)]);
        assert_eq!(posts().await?, 1);

        // Just before it is sent, the route is read again: whoever left it gets nothing, an admin too.
        let sent = json!({"incidents": ["1"], "routed": ["checkout"]});
        assert!(still_told(&pool, app, "UEDITOR", project, &sent).await?);
        assert!(!still_told(&pool, app, "UOWNER", project, &sent).await?);
        sqlx::query("UPDATE telemetry_incident_destinations SET routes=$2 WHERE project_id=$1")
            .bind(project).bind(route(&[owner.actor_id])).execute(&pool).await?;
        assert!(!still_told(&pool, app, "UEDITOR", project, &sent).await?);
        assert!(still_told(&pool, app, "UOWNER", project, &sent).await?);

        // The setup guide names whom each route reaches now, by that same rule.
        let mixed = json!([
            {"service": "checkout", "people": [editor.actor_id, owner.actor_id], "channel": true},
            {"service": "search", "people": [owner.actor_id], "channel": false},
        ]);
        sqlx::query("UPDATE telemetry_incident_destinations SET routes=$2 WHERE project_id=$1")
            .bind(project).bind(mixed).execute(&pool).await?;
        let own = |service: &str, people: &[&str], channel: bool| routes::Reached {
            service: service.into(),
            people: people.iter().map(|name| name.to_string()).collect(),
            channel,
        };
        assert_eq!(
            routes::reached(&pool, org, project).await?,
            [own("checkout", &["Editor", "Decider"], true), own("search", &["Decider"], false)]
        );
        // The admin turned direct messages off and the channel stopped: neither is named.
        sqlx::query("UPDATE chat_links SET dm_prompts=false WHERE external_user_id='UOWNER'").execute(&pool).await?;
        sqlx::query("UPDATE chat_project_channels SET stopped_at=now()").execute(&pool).await?;
        assert_eq!(
            routes::reached(&pool, org, project).await?,
            [own("checkout", &["Editor"], false), own("search", &[], false)]
        );
        Ok(())
    })
    .await
}
