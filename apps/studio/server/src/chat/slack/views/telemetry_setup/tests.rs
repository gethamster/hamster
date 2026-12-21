use super::*;

const KEY: &str = "Zm9vYmFyLXNlY3JldC1rZXktdGhhdC1tdXN0LW5vdC1sZWFr";

fn facts(direct: bool, admin: bool) -> CardFacts {
    CardFacts {
        project: Uuid::new_v4(),
        project_name: "Payments".into(),
        repository: Some("acme/card-check".into()),
        admins: vec!["Maya Lee".into(), "Sam Ortiz".into()],
        asker_is_admin: admin,
        direct,
    }
}

fn actions(blocks: &[Value]) -> Vec<String> {
    blocks
        .iter()
        .filter(|b| b["type"] == "actions")
        .flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default())
        .filter_map(|e| e["action_id"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_non_admin_alone_sees_the_admins_and_no_admin_action() {
    let (text, blocks) = card(&facts(true, false));
    assert!(actions(&blocks).is_empty(), "{blocks:?}");
    assert!(text.contains("Only a project admin can set this up: Maya Lee or Sam Ortiz."));

    // In a shared channel the button stays for any admin there, never as the asker's own.
    let (_, blocks) = card(&facts(false, false));
    assert_eq!(actions(&blocks), [SET_UP, NOT_NOW]);
    assert!(
        Value::Array(blocks.clone())
            .to_string()
            .contains("Only a project admin")
    );

    // An admin alone gets the buttons without the line about admins.
    let (_, blocks) = card(&facts(true, true));
    assert_eq!(actions(&blocks), [SET_UP, NOT_NOW]);
    assert!(
        !Value::Array(blocks)
            .to_string()
            .contains("Only a project admin")
    );
}

#[test]
fn the_card_says_hamster_and_names_the_repository() {
    let (text, blocks) = card(&facts(true, true));
    assert!(text.contains("`acme/card-check`"), "{text}");
    let all = format!("{text}{}", Value::Array(blocks));
    assert!(!all.contains("Chief"), "{all}");
}

fn reply(host: Option<&Host>, github: bool) -> String {
    setup_reply(&ReplyFacts {
        name: "card-check",
        environment: "production",
        repository: Some("acme/card-check"),
        github,
        host,
        thread: Some(
            "Opened thread: [Send card-check errors to Hamster](https://h.example/threads/1)."
                .into(),
        ),
        key_link: "https://h.example/#settings/projects/p/telemetry",
        endpoint: "https://h.example/otlp",
    })
}

#[test]
fn the_reply_gives_one_step_on_the_hosts_page_with_links() {
    let text = reply(Some(&Host::Vercel), true);
    assert!(
        text.contains("card-check deploys on Vercel. One step left:"),
        "{text}"
    );
    assert!(
        text.contains("[Copy your sending key](https://h.example/#settings/projects/p/telemetry)")
    );
    assert!(
        text.contains("[Vercel → card-check → Environment Variables](https://vercel.com/d?to=")
    );
    assert!(text.contains("`Authorization=Bearer%20<key>`"));
    assert!(text.contains("I'll reply here when the first batch arrives."));

    let generic = reply(None, true);
    assert!(generic.contains("Two steps left:"), "{generic}");
    assert!(generic.contains("`OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<key>`"));
    assert!(generic.contains("`OTEL_SERVICE_NAME=card-check`"));

    // Actions secrets on an Our Git repository has no page: the generic steps instead.
    assert!(reply(Some(&Host::GitHubActions), false).contains("Two steps left:"));
}

fn setup() -> Setup {
    Setup {
        id: Uuid::new_v4(),
        org: Uuid::new_v4(),
        project: Uuid::new_v4(),
        credential: Uuid::new_v4(),
        name: "card-check".into(),
        environment: "production".into(),
        host: Some("Vercel".into()),
        host_page: Some((
            "Vercel → card-check → Environment Variables".into(),
            "https://vercel.com/d?to=x".into(),
        )),
        thread: None,
        install: Some(Uuid::new_v4()),
        channel: "C1".into(),
        thread_ts: "1.0".into(),
    }
}

#[test]
fn after_the_timeout_hamster_names_causes_and_offers_check_again_and_a_confirmed_revoke() {
    let (text, blocks) = watch::timed_out(&setup(), "https://h.example/t");
    assert!(
        text.contains("No telemetry from *card-check* in 24 hours."),
        "{text}"
    );
    assert!(text.contains("the key is not set in <https://vercel.com/d?to=x|Vercel → card-check → Environment Variables>"), "{text}");
    assert!(text.contains("<https://h.example/t|Settings → Telemetry>"));
    assert_eq!(actions(&blocks), [CHECK, REVOKE]);
    let revoke = &blocks[1]["elements"][1];
    assert_eq!(revoke["confirm"]["confirm"]["text"], "Revoke key");
    assert_eq!(revoke["value"], setup_id_of(&blocks));
}

/// Signals' record decides the setup: a revoke ends it even after a batch, a batch is the
/// first batch, and nothing yet keeps it waiting.
#[test]
fn a_key_revoked_in_settings_ends_the_waiting_setup() {
    use crate::telemetry::setups::{Reading, reading};
    let at = "2026-12-21T18:27:29Z";
    assert_eq!(
        reading(&json!({"revoked_at": "2026-12-21T19:00:00Z", "last_received_at": at})),
        Reading::Revoked
    );
    assert_eq!(
        reading(&json!({"revoked_at": "", "last_received_at": at})),
        Reading::Received(at.into())
    );
    assert_eq!(
        reading(&json!({"revoked_at": "", "last_received_at": ""})),
        Reading::Waiting
    );
    assert_eq!(reading(&json!({})), Reading::Waiting);
}

/// When Signals cannot be read, the setup is unknown: no timeout reply, no closing, and the
/// next pass reads again. Only a week unread ends the watch, with one line and Check again.
#[test]
fn an_unreadable_signals_never_sends_the_timeout() {
    use crate::telemetry::setups::Reading;
    use watch::{Step, step};
    assert_eq!(step(None, true, false), Step::Wait);
    assert_eq!(step(None, false, false), Step::Wait);
    assert_eq!(step(None, true, true), Step::GiveUp);
    assert_eq!(
        step(Some(&Reading::Waiting), true, false),
        Step::Reply("timed_out_at")
    );
    assert_eq!(step(Some(&Reading::Waiting), false, false), Step::Wait);
    assert_eq!(
        step(Some(&Reading::Received("t".into())), false, false),
        Step::Reply("first_batch_at")
    );
    assert_eq!(step(Some(&Reading::Revoked), true, false), Step::Close);
}

/// A week without a Signals read is said once in the thread, never as a timeout, and Check
/// again stays.
#[test]
fn a_week_unread_says_so_once_with_check_again() {
    let setup = setup();
    let (text, blocks) = watch::unread(&setup);
    assert_eq!(
        text,
        "Hamster could not check telemetry for *card-check* for 7 days, so it stopped checking."
    );
    let buttons = blocks[1]["elements"].as_array().expect("buttons");
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0]["action_id"], CHECK);
    assert_eq!(buttons[0]["value"], setup.id.to_string());
}

/// Not now stays with the admins: anyone else is told privately, in Hamster's name.
#[test]
fn not_now_from_a_non_admin_is_refused_quietly() {
    assert!(NOT_NOW_REFUSED.starts_with("Only a project admin"));
    assert!(!NOT_NOW_REFUSED.contains("Chief"));
}

/// The thread asks its pull request to say it is safe to merge before the key is set.
#[test]
fn the_thread_brief_asks_for_the_merge_order_line() {
    let brief = thread_brief("card-check", "card-check");
    assert!(brief.contains(
        "\"Safe to merge before the key is set; telemetry starts once the OTEL_* variables are set.\""
    ));
    assert!(brief.contains("pull request description"));
}

/// The first-batch reply shows Signals' time in each reader's own time zone, never raw RFC 3339.
#[test]
fn the_first_batch_time_reads_in_each_readers_own_time_zone() {
    let first = watch::first_batch(
        "card-check",
        "2026-12-21T18:27:29.443899584Z",
        "https://h.example/t",
    );
    assert!(
        first.contains(
            "last received <!date^1797877649^{date_short_pretty} at {time}|2026-12-21 18:27 UTC>"
        ),
        "{first}"
    );
    assert!(!first.contains("18:27:29.4"), "{first}");
    assert!(first.contains("<https://h.example/t|Settings → Telemetry>"));
    // A time Studio cannot read is shown as Signals sent it.
    assert!(
        watch::first_batch("card-check", "soon", "https://h.example/t")
            .contains("last received soon)")
    );
}

fn setup_id_of(blocks: &[Value]) -> Value {
    blocks[1]["elements"][0]["value"].clone()
}

/// Everything Slack or the thread is sent is built without the key: no builder takes it, and
/// none of their output carries a key-shaped value.
#[test]
fn no_slack_payload_or_thread_text_carries_the_key() {
    let mut sent = vec![
        card(&facts(false, true)).0,
        Value::Array(card(&facts(false, true)).1).to_string(),
        reply(
            Some(&Host::Fly {
                app: Some("card-check".into()),
            }),
            true,
        ),
        reply(None, false),
        watch::first_batch("card-check", "now", "https://h.example/t"),
        thread_brief("card-check", "acme/card-check"),
    ];
    let (text, blocks) = watch::timed_out(&setup(), "https://h.example/t");
    sent.push(text);
    sent.push(Value::Array(blocks).to_string());
    let values = json!({
        "name": {"name": {"value": "card-check"}},
        "environment": {"environment": {"selected_option": {"value": "production"}}},
        "repository": {"repository": {"selected_option": {"value": "acme/card-check"}}},
    });
    // What the queued chat event stores for the submit.
    sent.push(fields(&values).expect("fields").to_string());
    for text in &sent {
        assert!(!text.contains(KEY), "{text}");
        assert!(!crate::telemetry::contains_token_key(
            &serde_json::from_str(text).unwrap_or(Value::Null)
        ));
        assert!(!text.contains("Bearer%20Zm9"), "{text}");
    }
    assert!(sent[5].contains("Never put a key or token"));
}

#[test]
fn the_dialog_refuses_a_missing_name_and_an_unknown_environment() {
    let values = |name: &str, env: &str| {
        json!({
            "name": {"name": {"value": name}},
            "environment": {"environment": {"selected_option": {"value": env}}},
        })
    };
    assert_eq!(fields(&values("", "production")).unwrap_err().0, "name");
    assert_eq!(fields(&values("a\nb", "production")).unwrap_err().0, "name");
    assert_eq!(
        fields(&values("app", "prod-eu")).unwrap_err().0,
        "environment"
    );
    assert_eq!(
        fields(&values("app", "staging")).unwrap()["repository"],
        Value::Null
    );
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn postgres_submit_checks_manage_access_again_as_the_linked_member() -> anyhow::Result<()> {
    use crate::system_mcp::events::tests as events;
    studio_db::test_util::isolated("telemetry_setup_admin", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let (owner, editor) = events::decider_and_editor(&state).await?;
        let project = owner.project_id;
        assert_eq!(admin_refusal(&state, &owner, project).await?, None);
        let refused = admin_refusal(&state, &editor, project)
            .await?
            .expect("an editor is refused");
        assert_eq!(
            refused,
            "Only a project admin can set this up. Decider can."
        );
        // A grant for another project never adds an application here.
        assert!(
            admin_refusal(&state, &owner, Uuid::new_v4())
                .await?
                .is_some()
        );

        // One read per setup per pass across all pods: a second pass right after finds nothing.
        let waiting = Uuid::new_v4();
        let revoked = Uuid::new_v4();
        let mut credentials = Vec::new();
        for (id, revoked_at) in [(waiting, "NULL"), (revoked, "now()")] {
            let credential = Uuid::new_v4();
            credentials.push(credential);
            sqlx::query(
                "INSERT INTO telemetry_applications(credential_id,project_id,environment,created_by) VALUES($1,$2,'staging',$3)",
            )
            .bind(credential)
            .bind(project)
            .bind(owner.actor_id)
            .execute(&state.pool)
            .await?;
            sqlx::query(&format!(
                "INSERT INTO telemetry_setups(id,operation,org_id,project_id,created_by,credential_id,name,key_ref,key_expires_at,channel,thread_ts,revoked_at,created_at) \
                 VALUES($1,$2,$3,$4,$5,$6,'card-check',$7,now()+interval '1 day','C1','1.1',{revoked_at},now()-interval '25 hours')"
            ))
            .bind(id)
            .bind(id.to_string())
            .bind(owner.org_id)
            .bind(project)
            .bind(owner.actor_id)
            .bind(credential)
            .bind(format!("studio-secret-{id}"))
            .execute(&state.pool)
            .await?;
        }
        let read = setups::by_id(&state, waiting).await?.expect("setup");
        assert_eq!(read.environment, "staging", "the environment is the application's");
        assert_eq!(read.install, None, "a setup outlives its Slack install");
        assert_eq!(watch::due(&state).await?, vec![(waiting, true, false)]);
        assert!(watch::due(&state).await?.is_empty(), "claimed for this pass");
        sqlx::query("UPDATE telemetry_setups SET next_check_at=now()")
            .execute(&state.pool)
            .await?;
        assert_eq!(watch::due(&state).await?, vec![(waiting, true, false)]);

        // A revoke from Settings marks the application and ends its setup.
        setups::close_for_credential(&state, credentials[0]).await?;
        let (app_revoked, setup_revoked): (bool, bool) = sqlx::query_as(
            "SELECT a.revoked_at IS NOT NULL, s.revoked_at IS NOT NULL FROM telemetry_applications a \
             JOIN telemetry_setups s USING (credential_id) WHERE s.id=$1",
        )
        .bind(waiting)
        .fetch_one(&state.pool)
        .await?;
        assert!(app_revoked && setup_revoked);

        Ok(())
    })
    .await
}
