use super::*;
use crate::chat::incident_notice::{Told, routes::Reached};

const KEY: &str = "Zm9vYmFyLXNlY3JldC1rZXktdGhhdC1tdXN0LW5vdC1sZWFr";

fn facts(direct: bool, admin: bool) -> CardFacts {
    CardFacts {
        project: Uuid::new_v4(),
        project_name: "Payments".into(),
        repository: RepositoryChoice::of(
            &[telemetry::Repository::new("acme/card-check".into(), false)],
            None,
        ),
        named: false,
        application: None,
        another: false,
        admins: vec!["Maya Lee".into(), "Sam Ortiz".into()],
        asker: Asker {
            direct,
            is_admin: admin,
            keeps_tokens: true,
        },
        other_projects: true,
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
fn no_button_and_no_short_answer_where_the_token_cannot_be_kept() {
    for (direct, is_admin) in [(true, true), (false, true), (false, false)] {
        let mut facts = facts(direct, is_admin);
        assert!(facts.asker.sees_set_up());
        facts.asker.keeps_tokens = false;
        assert!(!facts.asker.sees_set_up());
        assert!(actions(&card(&facts).1).is_empty());
    }
}

/// The short answer points at the button. When the card is not built, or Slack refuses it, or
/// it lost its button, the full guide follows in the same thread; otherwise it never does.
#[tokio::test]
async fn the_full_guide_follows_when_the_button_does_not_reach_slack() {
    use std::sync::atomic::Ordering::SeqCst;

    const GUIDE: &str = "The-full-guide";
    let _lock = api::SLACK_API_URL_LOCK.lock().await;
    let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
    let fixture = Wire::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let routes = axum::Router::new()
        .fallback(wire)
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    // SAFETY: serialized by SLACK_API_URL_LOCK.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    let install = Install {
        id: Uuid::nil(),
        provider: crate::chat::Provider::Slack,
        app_user_id: "UBOT".into(),
        token: "xoxb-test".into(),
        app_version: crate::chat::slack::MANIFEST_VERSION,
        managed: true,
    };
    let built = |button| {
        let (text, blocks) = card(&facts(true, button));
        Ok((text, blocks, button))
    };
    let not_built = || Err(AppError::Unavailable("a read failed".into()));
    let mut seen = vec![];
    for (card, refused, guide) in [
        (built(true), false, Some(GUIDE)),
        (built(true), true, Some(GUIDE)),
        (not_built(), false, Some(GUIDE)),
        (built(false), false, Some(GUIDE)),
        // The answer above was already the full guide.
        (built(true), true, None),
        (not_built(), false, None),
    ] {
        fixture.card_refused.store(refused, SeqCst);
        send_card(&install, "C1", "1.1", card, guide).await;
        let posted = std::mem::take(&mut *fixture.posted.lock().unwrap());
        assert!(posted.iter().all(|body| body.contains("1.1")), "{posted:?}");
        seen.push(
            posted
                .iter()
                .map(|body| {
                    if body.contains(GUIDE) {
                        "guide"
                    } else {
                        "card"
                    }
                })
                .collect::<Vec<_>>(),
        );
    }
    // SAFETY: as above.
    unsafe {
        match previous {
            Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
            None => std::env::remove_var("STUDIO_SLACK_API_URL"),
        }
    }
    server.abort();
    assert_eq!(
        seen,
        [
            vec!["card"],
            vec!["guide"],
            vec!["guide"],
            vec!["card", "guide"],
            vec![],
            vec![],
        ]
    );
}

#[test]
fn the_card_says_hamster_and_names_the_repository() {
    let (text, blocks) = card(&facts(true, true));
    assert!(text.contains("`acme/card-check`"), "{text}");
    let all = format!("{text}{}", Value::Array(blocks));
    assert!(!all.contains("Chief"), "{all}");
}

#[test]
fn the_card_says_how_to_correct_the_project_only_when_there_is_another() {
    let line = |other_projects| {
        let (_, blocks) = card(&CardFacts {
            other_projects,
            ..facts(true, true)
        });
        Value::Array(blocks)
            .to_string()
            .contains("Wrong project? Reply with the right one.")
    };
    assert!(line(true));
    assert!(!line(false));
    // The question about another application says it above the card, for a guessed project.
    let (_, blocks) = card(&CardFacts {
        another: true,
        ..facts(true, true)
    });
    assert!(!Value::Array(blocks).to_string().contains("Wrong project?"));
}

#[test]
fn the_button_names_the_project_and_fits_slack() {
    let label = |name: &str| {
        let (offer, blocks) = card(&CardFacts {
            project_name: name.into(),
            ..facts(true, true)
        });
        let button = blocks.iter().find(|b| b["type"] == "actions").unwrap()["elements"][0].clone();
        assert_eq!(button["action_id"], SET_UP);
        assert_eq!(button["text"]["type"], "plain_text");
        (offer, button["text"]["text"].as_str().unwrap().to_owned())
    };
    assert_eq!(label("Payments").1, "Set up in Payments");
    let long = label(&"é".repeat(90)).1;
    assert_eq!(long.chars().count(), 75);
    assert!(
        long.starts_with("Set up in é") && long.ends_with('…'),
        "{long}"
    );
    // The sentence is mrkdwn, so a name there cannot mention anyone.
    let (offer, _) = label("<!channel>");
    assert!(offer.contains("&lt;!channel&gt;"), "{offer}");
}

#[test]
fn the_card_for_another_application_names_it_and_its_button_carries_it() {
    let new = |name: &str, environment: Option<&str>| NewApplication {
        name: Some(name.into()),
        environment: environment.map(str::to_owned),
    };
    let shown = |application: NewApplication, another: bool| {
        let facts = CardFacts {
            application: Some(application),
            another,
            ..facts(true, true)
        };
        let (offer, blocks) = card(&facts);
        let buttons = blocks.iter().find(|b| b["type"] == "actions").unwrap()["elements"].clone();
        let pressed = Pressed::read(&buttons[0]["value"]).expect("the button's value");
        assert_eq!(pressed.project, facts.project);
        assert_eq!(id(&buttons[1]["value"]), Some(facts.project));
        (
            offer,
            buttons[0]["text"]["text"].as_str().unwrap().to_owned(),
            pressed,
        )
    };
    let cloudflare = new("noodler-cloudflare", Some("production"));
    let (offer, label, pressed) = shown(cloudflare.clone(), true);
    assert_eq!(
        offer,
        "Signals is on for Payments. I can add `noodler-cloudflare` (production) as another application, open a thread that adds OpenTelemetry to `acme/card-check`, and tell you here when the first errors arrive."
    );
    assert_eq!(label, "Add noodler-cloudflare to Payments");
    assert!(pressed.another && pressed.application == cloudflare);
    let (_, label, _) = shown(NewApplication::default(), true);
    assert_eq!(label, "Add another application to Payments");
    // A name cannot mention anyone, and Slack takes the longest one.
    let (offer, label, _) = shown(new("<!channel>", None), true);
    assert!(offer.contains("`&lt;!channel&gt;`"), "{offer}");
    assert_eq!(label, "Add <!channel> to Payments");
    let (_, label, pressed) = shown(new(&"é".repeat(NAME_MAX), None), true);
    assert_eq!(label, "Add another application to Payments");
    assert_eq!(pressed.application.name.unwrap().chars().count(), NAME_MAX);

    // The dialog has no qa, so the card does not offer it, but the button still carries it.
    let (offer, label, pressed) = shown(new("jobs", Some("qa")), true);
    assert!(
        offer.contains("add `jobs` as another application"),
        "{offer}"
    );
    assert_eq!(label, "Add jobs to Payments");
    assert_eq!(pressed.application.environment.as_deref(), Some("qa"));

    // The first application's card reads as it does without a name; only its dialog knows it.
    let (offer, label, pressed) = shown(cloudflare.clone(), false);
    assert_eq!(offer, card(&facts(true, true)).0);
    assert_eq!(label, "Set up in Payments");
    assert!(!pressed.another && pressed.application == cloudflare);
    // A card from before carries the project alone.
    let project = Uuid::new_v4();
    let old = Pressed::read(&json!(project.to_string())).expect("a project");
    assert!(old.project == project && old.application == NewApplication::default());
    assert!(Pressed::read(&json!("nonsense")).is_none());
}

fn reply(host: Option<&Host>, github: bool) -> String {
    setup_reply(&ReplyFacts {
        project: "Payments",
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
        told: None,
    })
}

/// Who hears about an incident, after Set it up: people by name only in a direct message.
#[test]
fn the_reply_says_who_is_told_and_names_nobody_in_a_channel() {
    let said = |environment: &str, direct: bool, names: &[&str], channel: Option<&str>| {
        told::line(
            "card-check",
            environment,
            direct,
            Some(&Told {
                names: names.iter().map(|name| (*name).to_owned()).collect(),
                channel: channel.map(str::to_owned),
                routes: vec![],
            }),
            "https://h.example/t",
            "https://h.example/s",
        )
        .expect("a line")
    };
    let opens = "When errors repeat in *card-check*, I open an incident";
    let change = "Change this in [Settings → Telemetry](https://h.example/t).";
    let two = ["Maya Lee", "Sam Ortiz"];
    for (direct, names, channel, told) in [
        (true, &two[..], None, "DM Maya Lee and Sam Ortiz"),
        (
            true,
            &two[..],
            Some("ops"),
            "DM Maya Lee and Sam Ortiz and post in #ops",
        ),
        (true, &two[..1], None, "DM Maya Lee"),
        (true, &[], Some("ops"), "post in #ops"),
        (false, &two[..], None, "send a direct message to 2 people"),
        (
            false,
            &two[..1],
            Some("ops"),
            "send a direct message to 1 person and post in the project's incident channel",
        ),
        (
            false,
            &[],
            Some("ops"),
            "post in the project's incident channel",
        ),
    ] {
        assert_eq!(
            said("production", direct, names, channel),
            format!("{opens} and {told}. {change}")
        );
    }
    for direct in [true, false] {
        assert_eq!(
            said("prod", direct, &[], None),
            format!(
                "{opens}, but nobody gets a message about it now. Choose who is told in [Settings → Telemetry](https://h.example/t)."
            )
        );
        assert_eq!(
            said("staging", direct, &two, Some("ops")),
            "I send messages only about production incidents. Incidents in staging show on [Signals](https://h.example/s)."
        );
    }
    // The application may report as a service with its own alerts: the line says these differ.
    for (names, start) in [
        (
            &two[..1],
            "When errors repeat in *card-check*, I open an incident and DM Maya Lee. Change",
        ),
        (
            &[][..],
            "When errors repeat in *card-check*, I open an incident, but nobody gets a message",
        ),
    ] {
        let told = Told {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            channel: None,
            routes: vec![Reached {
                service: "billing".into(),
                people: vec!["Zoe Park".into()],
                channel: true,
            }],
        };
        let line = told::line(
            "card-check",
            "production",
            true,
            Some(&told),
            "https://h.example/t",
            "https://h.example/s",
        )
        .expect("a line");
        assert!(line.starts_with(start), "{line}");
        assert!(
            line.ends_with(
                "/t). A service with its own alerts tells the people chosen for it instead."
            ),
            "{line}"
        );
    }
    // A name is words, never a link or a mention.
    let odd = said("production", true, &["<!channel> [x](https://e)"], None);
    assert!(
        odd.contains(r"DM \<!channel\> \[x\]\(https://e\). Change"),
        "{odd}"
    );
    // Not readable: no line, and never "nobody".
    let unread = |environment| {
        told::line(
            "card-check",
            environment,
            true,
            None,
            "https://h.example/t",
            "https://h.example/s",
        )
    };
    assert_eq!(unread("production"), None);
    assert!(unread("staging").is_some());
}

#[test]
fn the_reply_gives_the_variables_once_in_one_block() {
    let text = reply(Some(&Host::Vercel), true);
    assert!(
        text.starts_with("Added *card-check* (production) to Payments."),
        "{text}"
    );
    assert!(
        text.contains("card-check deploys on Vercel. Two steps left:"),
        "{text}"
    );
    assert!(text.contains("[Copy your token](https://h.example/#settings/projects/p/telemetry)"));
    assert!(
        text.contains("[Vercel → card-check → Environment Variables](https://vercel.com/d?to=")
    );
    assert!(text.contains("I'll reply here when the first batch arrives."));

    let generic = reply(None, true);
    assert!(generic.contains("Two steps left:"), "{generic}");
    let block = "\n\n```\nOTEL_EXPORTER_OTLP_ENDPOINT=https://h.example/otlp\nOTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf\nOTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>\nOTEL_SERVICE_NAME=card-check\n```\n\n";
    for reply in [&text, &generic] {
        assert!(reply.contains(block), "{reply}");
        assert_eq!(reply.matches("OTEL_SERVICE_NAME").count(), 1, "{reply}");
    }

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
        repository: None,
        thread: None,
        revoked: false,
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
    assert!(text.contains("the token is not set in <https://vercel.com/d?to=x|Vercel → card-check → Environment Variables>"), "{text}");
    assert!(text.contains("<https://h.example/t|Settings → Telemetry>"));
    assert_eq!(actions(&blocks), [CHECK, REVOKE]);
    let revoke = &blocks[1]["elements"][1];
    assert_eq!(revoke["confirm"]["confirm"]["text"], "Revoke token");
    assert_eq!(revoke["value"], setup_id_of(&blocks));
}

/// With no thread, nothing waits on a thread's change: the existing code may not cover the app,
/// and the person can still open one.
#[test]
fn after_the_timeout_an_app_without_a_thread_can_open_one() {
    let mut setup = setup();
    setup.repository = Some("internal/shop".into());
    let (text, blocks) = watch::timed_out(&setup, "https://h.example/t");
    assert!(!text.contains("the thread's change"), "{text}");
    assert!(
        text.contains("the repository has no OpenTelemetry code for this app"),
        "{text}"
    );
    assert_eq!(actions(&blocks), [CHECK, OPEN_THREAD, REVOKE]);

    setup.thread = Some(Uuid::new_v4());
    let (text, blocks) = watch::timed_out(&setup, "https://h.example/t");
    assert!(text.contains("the thread's change"), "{text}");
    assert_eq!(actions(&blocks), [CHECK, REVOKE]);

    // After a press the link follows those buttons.
    let line = "Opened thread: [Send x](https://h.example/x).";
    let (text, blocks) = watch::with_thread(&setup, "https://h.example/t", line);
    let line = "Opened thread: <https://h.example/x|Send x>.";
    assert_eq!(actions(&blocks), [CHECK, REVOKE]);
    assert!(text.ends_with(line), "{text}");
    assert_eq!(blocks.last().unwrap()["text"]["text"], line);
}

#[test]
fn existing_export_code_is_named_without_a_promise() {
    let text = already_exports("foundry", "oss-system");
    assert!(text.contains("in `oss-system`, so I opened no thread."));
    assert!(text.contains("I can't tell from the code whether it sends the errors of foundry."));
    assert!(text.contains("replacing them moves that telemetry here"));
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
    // A plain read can miss an exporter, so every thread checks the code first.
    assert!(brief.contains("First check what exists"), "{brief}");
    assert!(brief.contains("never add a second exporter"), "{brief}");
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
    assert!(
        first.starts_with("*card-check* sent its first batch"),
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

/// An admin's application name is words, never a mention: Slack gets it escaped everywhere.
#[test]
fn an_application_name_never_notifies_the_channel() {
    let mut setup = setup();
    setup.name = "<!channel>".into();
    let (timed_out, timed_out_blocks) = watch::timed_out(&setup, "https://h.example/t");
    let (unread, unread_blocks) = watch::unread(&setup);
    for text in [
        watch::first_batch(&setup.name, "soon", "https://h.example/t"),
        timed_out,
        timed_out_blocks[0]["text"]["text"].to_string(),
        unread,
        unread_blocks[0]["text"]["text"].to_string(),
    ] {
        assert!(text.contains("*&lt;!channel&gt;*"), "{text}");
        assert!(!text.contains("<!channel>"), "{text}");
    }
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
    for refused in ["Checkout API", "-api", "café"] {
        assert_eq!(
            fields(&values(refused, "production")).unwrap_err(),
            (
                "name",
                "Start with a letter or number. After that, use letters, numbers, dots, dashes, colons and underscores, with no spaces."
            ),
            "{refused}"
        );
    }
    for accepted in ["a.b_c:d-e", "7up", " checkout "] {
        assert!(
            fields(&values(accepted, "production")).is_ok(),
            "{accepted}"
        );
    }
    assert_eq!(
        fields(&values("app", "prod-eu")).unwrap_err().0,
        "environment"
    );
    assert_eq!(
        fields(&values("app", "staging")).unwrap()["repository"],
        Value::Null
    );
    let mut unchosen = values("app", "staging");
    unchosen["repository"] = json!({"repository": {"selected_option": null}});
    assert_eq!(
        fields(&unchosen).unwrap_err(),
        ("repository", "Choose the repository your app runs from.")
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

/// What the fixture's Signals and Slack answer, and every message Slack took.
#[derive(Clone, Default)]
struct Wire {
    /// None: Signals cannot be read. Some(""): nothing received yet.
    last_received: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    slack_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Slack takes every message but the setup card.
    card_refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    posted: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

async fn wire(
    axum::extract::State(wire): axum::extract::State<Wire>,
    uri: axum::http::Uri,
    body: String,
) -> (axum::http::StatusCode, axum::Json<Value>) {
    use axum::{Json, http::StatusCode};
    if let Some(id) = uri.path().strip_prefix("/v1/telemetry/credentials/") {
        let project = std::env::var("TELEMETRY_WATCH_PROJECT").unwrap_or_default();
        return match &*wire.last_received.lock().unwrap() {
            Some(at) => (
                StatusCode::OK,
                Json(
                    json!({"id":id,"tenant_id":"tenant-watch","project_id":project,
                    "scope":"product","revoked_at":"","last_received_at":at}),
                ),
            ),
            None => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))),
        };
    }
    let refused = wire.card_refused.load(std::sync::atomic::Ordering::SeqCst)
        && body.contains("telemetry_setup");
    if refused || wire.slack_down.load(std::sync::atomic::Ordering::SeqCst) {
        return (
            StatusCode::OK,
            Json(json!({"ok":false,"error":"internal_error"})),
        );
    }
    wire.posted.lock().unwrap().push(body);
    (
        StatusCode::OK,
        Json(json!({"ok":true,"channel":"C1","ts":"2.0","message":{"ts":"2.0","thread_ts":"1.1"}})),
    )
}

/// A reply Slack does not take is owed until it is posted, for 24 hours from its first claim,
/// whatever the setup's age, and is posted once however many servers run a pass.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn postgres_a_reply_that_failed_after_its_claim_is_retried_once() -> anyhow::Result<()> {
    use crate::integrations::conversations::fake_harness::Environment;
    use crate::system_mcp::events::tests as events;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering::SeqCst;

    let _lock = api::SLACK_API_URL_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _env = Environment::capture();
    let _more = Environment::keys(&[
        "STUDIO_SLACK_API_URL",
        "STUDIO_SIGNALS_URL",
        "STUDIO_PROJECT_SECRETS_GCLOUD",
        "STUDIO_PROJECT_SECRETS_PROJECT",
        "TELEMETRY_WATCH_PROJECT",
    ]);
    // A stand-in for the secret store: it prints a fixture token, or fails once removed.
    let temporary = tempfile::tempdir()?;
    let secrets = temporary.path().join("secret-fixture");
    let stand_in = secrets.clone();
    let secrets_up = move |up: bool| -> std::io::Result<()> {
        let code = if up {
            "printf xoxb-local-fixture"
        } else {
            "exit 1"
        };
        std::fs::write(&stand_in, format!("#!/bin/sh\n{code}\n"))?;
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o700))
    };
    secrets_up(true)?;
    let fixture = Wire::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let routes = axum::Router::new()
        .fallback(wire)
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    // SAFETY: database tests run one at a time; `Environment` restores these.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &url);
        std::env::set_var("STUDIO_SIGNALS_URL", &url);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &secrets);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
    }
    let result = studio_db::test_util::isolated("telemetry_setup_retry", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let (owner, _) = events::decider_and_editor(&state).await?;
        let project = owner.project_id;
        // SAFETY: as above.
        unsafe {
            std::env::set_var("TELEMETRY_WATCH_PROJECT", project.to_string());
            std::env::set_var(
                "STUDIO_BACKEND_CREDENTIALS_JSON",
                json!({project.to_string(): {"organizationId":owner.org_id,
                    "tenantId":"tenant-watch","signalsToken":"operator"}})
                .to_string(),
            );
        }
        sqlx::query("UPDATE projects SET backend_tenant_id='tenant-watch', backend_project_id=$2 WHERE id=$1")
            .bind(project)
            .bind(project.to_string())
            .execute(&pool)
            .await?;
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','U_BOT',$3,1)")
            .bind(install)
            .bind(owner.org_id)
            .bind(format!("system-project-{install}-{}", Uuid::new_v4()))
            .execute(&pool)
            .await?;
        let add = async |age: &str| -> anyhow::Result<Uuid> {
            let (id, credential) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO telemetry_applications(credential_id,project_id,environment,created_by) VALUES($1,$2,'staging',$3)")
                .bind(credential)
                .bind(project)
                .bind(owner.actor_id)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO telemetry_setups(id,operation,org_id,project_id,created_by,credential_id,name,key_expires_at,install_id,channel,thread_ts,created_at) \
                 VALUES($1,$1::text,$2,$3,$4,$5,'card-check',now()+interval '1 day',$6,'C1','1.1',now()-$7::interval)")
                .bind(id)
                .bind(owner.org_id)
                .bind(project)
                .bind(owner.actor_id)
                .bind(credential)
                .bind(install)
                .bind(age)
                .execute(&pool)
                .await?;
            Ok(id)
        };
        // One pass now, whatever the last pass moved `next_check_at` to.
        let pass = async || -> anyhow::Result<()> {
            sqlx::query("UPDATE telemetry_setups SET next_check_at=now()").execute(&pool).await?;
            Ok(watch::pass(&state).await?)
        };
        // (first batch claimed, timeout claimed, a reply still owed)
        let row = async |id: Uuid| -> anyhow::Result<(bool, bool, bool)> {
            Ok(sqlx::query_as("SELECT first_batch_at IS NOT NULL, timed_out_at IS NOT NULL, reply_claimed_at IS NOT NULL FROM telemetry_setups WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?)
        };
        let posted = || std::mem::take(&mut *fixture.posted.lock().unwrap());
        let signals = |at: Option<&str>| *fixture.last_received.lock().unwrap() = at.map(Into::into);
        let batch = Some("2026-12-21T18:27:29Z");

        // A batch 72 hours in, past the old window: the install cannot load, then Slack fails.
        let late = add("72 hours").await?;
        signals(batch);
        let read = setups::by_id(&state, late).await?.expect("setup");
        assert!(matches!(
            setups::last_received(&state, &read).await?,
            Reading::Received(_)
        ));
        secrets_up(false)?;
        pass().await?;
        assert_eq!(row(late).await?, (false, false, true), "still owed without the install");
        secrets_up(true)?;
        fixture.slack_down.store(true, SeqCst);
        pass().await?;
        assert_eq!(row(late).await?, (false, false, true), "still owed after a failed post");
        assert!(posted().is_empty());
        // Slack is back, and two servers run a pass at once.
        fixture.slack_down.store(false, SeqCst);
        sqlx::query("UPDATE telemetry_setups SET next_check_at=now()").execute(&pool).await?;
        let (one, two) = tokio::join!(watch::pass(&state), watch::pass(&state));
        one?;
        two?;
        let sent = posted();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("first+batch") || sent[0].contains("first batch"), "{sent:?}");
        assert_eq!(row(late).await?, (true, false, false));

        // The 7-day line gets its own 24 hours too.
        let unread = add("7 days 1 hour").await?;
        signals(None);
        fixture.slack_down.store(true, SeqCst);
        pass().await?;
        assert_eq!(row(unread).await?, (false, false, true));
        fixture.slack_down.store(false, SeqCst);
        pass().await?;
        assert_eq!(posted().len(), 1);
        assert_eq!(row(unread).await?, (false, true, false));
        pass().await?;
        assert!(posted().is_empty(), "said once");

        // Timeout, then Check again finds a batch and its post fails: the watcher posts it, on
        // 24 hours of its own.
        let checked = add("25 hours").await?;
        signals(Some(""));
        pass().await?;
        assert_eq!(posted().len(), 1, "the timeout");
        assert_eq!(row(checked).await?, (false, true, false));
        sqlx::query("UPDATE telemetry_setups SET reply_claimed_at=now()-interval '30 hours' WHERE id=$1")
            .bind(checked)
            .execute(&pool)
            .await?;
        signals(batch);
        fixture.slack_down.store(true, SeqCst);
        let setup = setups::by_id(&state, checked).await?.expect("setup");
        watch::check(&state, "xoxb-local-fixture", &setup, "C1", "1.1").await?;
        assert_eq!(row(checked).await?, (false, false, true), "waiting again");
        fixture.slack_down.store(false, SeqCst);
        pass().await?;
        assert_eq!(posted().len(), 1, "the first batch");
        assert_eq!(row(checked).await?, (true, false, false));

        // 24 hours of failed posts: it stops waiting, and later passes leave it alone.
        let dead = add("25 hours").await?;
        fixture.slack_down.store(true, SeqCst);
        pass().await?;
        sqlx::query("UPDATE telemetry_setups SET reply_claimed_at=now()-interval '25 hours' WHERE id=$1")
            .bind(dead)
            .execute(&pool)
            .await?;
        pass().await?;
        assert_eq!(row(dead).await?, (true, false, false), "given up");
        fixture.slack_down.store(false, SeqCst);
        pass().await?;
        assert!(posted().is_empty());
        Ok(())
    })
    .await;
    server.abort();
    result
}

/// What the card fixture's Signals and Slack answer, every card edit and reply, the
/// applications Signals added, and the requests to an Our Git repository.
#[derive(Clone, Default)]
struct CardWire {
    signals_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    edits_refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    edits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    replies: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    added: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    git_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

async fn card_wire(
    axum::extract::State(wire): axum::extract::State<CardWire>,
    uri: axum::http::Uri,
    body: String,
) -> (axum::http::StatusCode, axum::Json<Value>) {
    use axum::{Json, http::StatusCode};
    use std::sync::atomic::Ordering::SeqCst;
    let body = url::form_urlencoded::parse(body.as_bytes())
        .map(|(key, value)| format!("{key}{value}"))
        .collect::<String>();
    let path = uri.path();
    if path.starts_with("/git/") {
        wire.git_reads.fetch_add(1, SeqCst);
        return (StatusCode::NOT_FOUND, Json(json!({})));
    }
    if path.starts_with("/v1/") {
        if wire.signals_down.load(SeqCst) {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
        }
        if path.ends_with("/credentials") {
            wire.added.fetch_add(1, SeqCst);
        }
        return (
            StatusCode::OK,
            Json(json!({"id":Uuid::new_v4(),"token":KEY})),
        );
    }
    if path.ends_with("users.info") {
        return (
            StatusCode::OK,
            Json(json!({"ok":true,"user":{"id":"U1","team_id":"T1"}})),
        );
    }
    if path.ends_with("chat.update") {
        if wire.edits_refused.load(SeqCst) {
            return (
                StatusCode::OK,
                Json(json!({"ok":false,"error":"internal_error"})),
            );
        }
        wire.edits.lock().unwrap().push(body);
    } else {
        wire.replies.lock().unwrap().push(body);
    }
    (
        StatusCode::OK,
        Json(json!({"ok":true,"channel":"C1","ts":"9.0","message":{"ts":"9.0","thread_ts":"1.1"}})),
    )
}

/// The card follows its submitted form: no buttons while it runs, who set it up when it is
/// done, the buttons again when it is not, and one application per card.
#[test]
#[ignore = "needs PostgreSQL"]
fn postgres_the_card_follows_its_form_and_adds_one_application() -> anyhow::Result<()> {
    worker::slack_fixture::on_large_stack(the_card_follows_its_form)
}

async fn the_card_follows_its_form() -> anyhow::Result<()> {
    use crate::integrations::conversations::fake_harness::Environment;
    use crate::system_mcp::events::tests as events;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering::SeqCst;

    let _lock = api::SLACK_API_URL_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _env = Environment::capture();
    let _more = Environment::keys(&[
        "STUDIO_SLACK_API_URL",
        "STUDIO_SIGNALS_URL",
        "STUDIO_PROJECT_SECRETS_GCLOUD",
        "STUDIO_PROJECT_SECRETS_PROJECT",
        "STUDIO_OUR_GIT_MERGE_TOKEN",
    ]);
    let temporary = tempfile::tempdir()?;
    let secrets = temporary.path().join("secret-fixture");
    std::fs::write(&secrets, "#!/bin/sh\nprintf xoxb-local-fixture\n")?;
    std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o700))?;
    let fixture = CardWire::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let routes = axum::Router::new()
        .fallback(card_wire)
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    // SAFETY: database tests run one at a time; `Environment` restores these. The key stays:
    // the process reads it once.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &url);
        std::env::set_var("STUDIO_SIGNALS_URL", &url);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &secrets);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
        std::env::set_var("STUDIO_HARNESS_URL", &url);
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "card-fixture");
        std::env::set_var(
            "STUDIO_SECRETS_KEYS",
            "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        );
    }
    let result = studio_db::test_util::isolated("telemetry_setup_card", |pool| async move {
        crate::variables::sealed::register(&pool);
        let state = events::state_for(pool.clone()).await?;
        let (owner, editor) = events::decider_and_editor(&state).await?;
        let project = owner.project_id;
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                "STUDIO_BACKEND_CREDENTIALS_JSON",
                json!({project.to_string(): {"organizationId":owner.org_id,
                    "tenantId":"tenant-card","signalsToken":"operator"}})
                .to_string(),
            );
        }
        sqlx::query("UPDATE projects SET backend_tenant_id='tenant-card', backend_project_id=$2 WHERE id=$1")
            .bind(project)
            .bind(project.to_string())
            .execute(&pool)
            .await?;
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','U_BOT',$3,$4)")
            .bind(install)
            .bind(owner.org_id)
            .bind(format!("system-project-{install}-{}", Uuid::new_v4()))
            .bind(crate::chat::slack::MANIFEST_VERSION)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U1',$3,$4)")
            .bind(Uuid::new_v4())
            .bind(install)
            .bind(owner.actor_id)
            .bind(owner.id)
            .execute(&pool)
            .await?;
        // A submitted form, as `enqueue` saves it.
        let submit = async |view: &str, card: Option<&str>, connection: Uuid| -> anyhow::Result<()> {
            let mut request = json!({"project":project,"source":["C1","1.1"]});
            if let Some(card) = card {
                request["card"] = json!(card);
            }
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
                .bind(install)
                .bind(format!("view:{view}"))
                .bind(json!({"kind":DECIDE,
                    "form":{"user":"U1","connection":connection,"request":{"TelemetrySetUp":request}},
                    "fields":{"name":"noodler","environment":"production","repository":null}}))
                .execute(&pool)
                .await?;
            Ok(())
        };
        let run = async || -> anyhow::Result<()> {
            assert!(worker::next_action(&state).await?, "a form was due");
            Ok(())
        };
        let edits = || std::mem::take(&mut *fixture.edits.lock().unwrap());
        let replies = || std::mem::take(&mut *fixture.replies.lock().unwrap());
        let added = || fixture.added.swap(0, SeqCst);
        let buttons = |edit: &str| edit.contains(SET_UP) && edit.contains(NOT_NOW);

        // Submitted: the buttons go at once, then the card says who set up what.
        submit("V1", Some("2.0"), owner.id).await?;
        run().await?;
        let shown = edits();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(shown.iter().all(|edit| edit.contains("2.0")
            && !edit.contains("I can add an application")
            && !edit.contains(SET_UP)
            && !edit.contains(NOT_NOW)
            && !edit.contains(KEY)), "{shown:?}");
        assert!(shown[0].contains("Setting up noodler (production)..."));
        assert!(shown[1].contains("Set up by <@U1>: noodler (production)."));
        assert!(shown[1].contains("|Settings → Telemetry>"), "{shown:?}");
        let sent = replies();
        assert!(sent[0].contains("Two steps left"));
        assert!(sent[0].contains("send a direct message to 1 person. Change this in"), "{sent:?}");
        assert_eq!(added(), 1);

        // Not now from a client that still shows the buttons leaves that card, and works on
        // another. The form carries the card it was opened from.
        let loaded = crate::chat::install(&state, install).await?.expect("install");
        let click = |card: &str| json!({"team":{"id":"T1"},"channel":{"id":"C1"},
            "message":{"ts":card,"thread_ts":"1.1"},"actions":[{"value":project}]});
        act(&state, &loaded, "U1", NOT_NOW, &click("2.0")).await?;
        assert!(edits().is_empty());
        act(&state, &loaded, "U1", NOT_NOW, &click("2.5")).await?;
        assert!(edits()[0].contains("Not now. Ask me again"));
        let person = member(&state, install, "U1", "T1").await?;
        let view = form(&state, &loaded, "U1", &person, &click("2.0")).await?;
        let metadata: Value =
            serde_json::from_str(view["private_metadata"].as_str().expect("metadata"))?;
        assert_eq!(metadata["request"]["TelemetrySetUp"]["card"], "2.0");

        // The dialog opens with the application the person named, in its environment.
        let mut named = click("2.0");
        named["actions"][0]["value"] = json!(json!({"project":project,"another":true,
            "application":{"name":"noodler-cloudflare","environment":"staging"}}).to_string());
        let filled = form(&state, &loaded, "U1", &person, &named).await?;
        assert_eq!(filled["blocks"][1]["element"]["initial_value"], "noodler-cloudflare");
        assert_eq!(filled["blocks"][2]["element"]["initial_option"]["value"], "staging");
        assert!(!filled.to_string().contains("Analyze new incidents"), "{filled}");
        let metadata: Value =
            serde_json::from_str(filled["private_metadata"].as_str().expect("metadata"))?;
        assert_eq!(metadata["request"]["TelemetrySetUp"]["another"], true);
        // An environment the dialog does not have: none is chosen, and the link has it.
        named["actions"][0]["value"] = json!(json!({"project":project,"another":true,
            "application":{"name":"noodler","environment":"qa"}}).to_string());
        let qa = form(&state, &loaded, "U1", &person, &named).await?;
        assert_eq!(qa["blocks"][1]["element"]["initial_value"], "noodler");
        assert!(qa["blocks"][2]["element"]["initial_option"].is_null(), "{qa}");
        let line = qa["blocks"][3]["elements"][0]["text"].as_str().expect("a line");
        assert!(line.starts_with("This form does not have the `qa` environment."), "{line}");
        assert!(line.contains("/telemetry?add=noodler&environment=qa|Settings → Telemetry>"), "{line}");
        assert!(!qa.to_string().contains("Analyze new incidents"), "{qa}");

        // Another environment replaces the incident choices with one line, and production
        // brings them back. The rest of the dialog stays.
        replies();
        let blocks = |view: &Value| view["blocks"].as_array().expect("blocks").clone();
        let change = |view: &Value, environment: &str| {
            let mut open = view.clone();
            open["id"] = json!("V0");
            json!({"view":open,"actions":[{"action_id":ENVIRONMENT,
                "selected_option":{"value":environment}}]})
        };
        assert!(json!(blocks(&view)).to_string().contains("Analyze new incidents"));
        environment_changed(&state, &loaded, "U1", &change(&view, "staging")).await?;
        let shown = replies();
        assert!(shown.len() == 1 && shown[0].contains("Only incidents of production applications are analyzed.")
            && !shown[0].contains("Analyze new incidents") && shown[0].contains("never in Slack"), "{shown:?}");
        environment_changed(&state, &loaded, "U1", &change(&view, "production")).await?;
        assert!(replies()[0].contains("Analyze new incidents"));
        assert!(environment_changed(&state, &loaded, "U2", &change(&view, "staging")).await.is_err());
        assert!(replies().is_empty());

        // The name is always the person's. One repository is selected; with two they choose.
        let click_block = |block: &Value| {
            let mut raw = click("2.0");
            raw["actions"][0]["block_id"] = block.clone();
            raw
        };
        let fields_of = async |raw: Value| -> anyhow::Result<(Value, Value)> {
            let view = form(&state, &loaded, "U1", &person, &raw).await?;
            let element = |id: &str| {
                view["blocks"].as_array().unwrap().iter()
                    .find(|block| block["block_id"] == id)
                    .map(|block| block["element"].clone())
                    .unwrap_or_default()
            };
            Ok((
                element("name")["initial_value"].clone(),
                element("repository")["initial_option"]["value"].clone(),
            ))
        };
        let connect = async |name: &str| -> anyhow::Result<()> {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token',$3,'organization',$2,$3,$3,$3,'active')")
                .bind(id).bind(owner.org_id).bind(id.to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'o/'||$3,'main',true)")
                .bind(id).bind(project).bind(name).execute(&pool).await?;
            Ok(())
        };
        // The project moved here from GitHub: the old link stays, and is no second choice.
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,91,'fixture','Organization')")
            .bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,91,92,'old/card-check','main')")
            .bind(project).bind(owner.org_id).execute(&pool).await?;
        assert_eq!(fields_of(click("2.0")).await?, (Value::Null, json!("old/card-check")));
        connect("card-check").await?;
        assert_eq!(fields_of(click("2.0")).await?, (Value::Null, json!("o/card-check")));
        sqlx::query("DELETE FROM project_repositories WHERE project_id=$1")
            .bind(project).execute(&pool).await?;
        // The card the person's words make, and the repository its button selects.
        let offer = async |named: &str| -> anyhow::Result<(String, Value)> {
            let offered = json!({"projectId": project, "repository": named});
            let (text, blocks, _) = reply_card(&state, &loaded, &owner, "C1", &offered).await?;
            let block = &blocks[1]["block_id"];
            assert!(block.as_str().is_some_and(|id| id.len() <= 255), "{block}");
            Ok((text, fields_of(click_block(block)).await?.1))
        };
        // A name that is not connected asks, also when only one repository is.
        let (text, selected) = offer("gone").await?;
        assert!(text.contains("is not connected") && !text.contains("card-check"), "{text}");
        assert_eq!(selected, Value::Null);
        connect("a-library").await?;
        assert_eq!(fields_of(click("2.0")).await?, (Value::Null, Value::Null));
        let (text, selected) = offer("card-check").await?;
        assert!(text.contains("`card-check`"), "{text}");
        assert_eq!(selected, "o/card-check");
        // Slack takes 100 options of 150 characters: the named one is among them.
        let long = format!("z{}", "y".repeat(180));
        connect(&long).await?;
        for n in 0..100 {
            connect(&format!("r{n}")).await?;
        }
        assert_eq!(offer(&long).await?.1, json!(option_value(&format!("o/{long}"))));
        let block = json!(format!("{CARD_BLOCK} {}", option_value(&format!("o/{long}"))));
        let view = form(&state, &loaded, "U1", &person, &click_block(&block)).await?;
        let menu = &view["blocks"][3]["element"];
        let options = menu["options"].as_array().expect("options");
        assert_eq!(options.len(), SLACK_SELECT_MAX_OPTIONS);
        assert!(options.iter().all(|o| o["value"].as_str().is_some_and(|v| v.len() <= 150)));
        assert_eq!(menu["initial_option"], options[0]);
        assert_eq!(options[0]["value"], json!(option_value(&format!("o/{long}"))));
        assert!(view.to_string().contains("shows 100 of 103 repositories"), "{view}");
        sqlx::query("DELETE FROM our_git_repositories WHERE project_id=$1")
            .bind(project)
            .execute(&pool)
            .await?;

        // Another form from that card adds nothing and leaves the card.
        submit("V2", Some("2.0"), owner.id).await?;
        run().await?;
        assert!(edits().is_empty());
        assert!(replies()[0].contains("already submitted the form from this card"));
        assert_eq!(added(), 0);

        // Two forms at once from one card: one application.
        submit("V3", Some("3.0"), owner.id).await?;
        submit("V4", Some("3.0"), owner.id).await?;
        let (one, two) = tokio::join!(run(), run());
        one?;
        two?;
        assert_eq!(added(), 1);
        let (_, sent) = (edits(), replies());
        assert_eq!(sent.len(), 2, "{sent:?}");

        // Signals refuses: the buttons are back, and pressing again works.
        fixture.signals_down.store(true, SeqCst);
        submit("V5", Some("4.0"), owner.id).await?;
        run().await?;
        let shown = edits();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(!buttons(&shown[0]) && buttons(&shown[1]), "{shown:?}");
        assert!(replies()[0].contains("Press the button again"));
        fixture.signals_down.store(false, SeqCst);
        submit("V6", Some("4.0"), owner.id).await?;
        run().await?;
        assert!(edits()[1].contains("Set up by <@U1>"));
        assert_eq!((added(), replies().len()), (1, 1));

        // The member loses access between two tries: no reply, but the buttons are back.
        submit("V7", Some("5.0"), Uuid::new_v4()).await?;
        sqlx::query("UPDATE chat_events SET envelope=envelope||$1 WHERE event_id='view:V7'")
            .bind(json!({"telemetryCard":{"text":"Offer",
                "blocks":card(&facts(true, true)).1}}))
            .execute(&pool)
            .await?;
        run().await?;
        let shown = edits();
        assert!(shown.len() == 1 && buttons(&shown[0]), "{shown:?}");

        let again = async |view: &str| -> anyhow::Result<()> {
            sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE event_id=$1 AND state='queued'")
                .bind(format!("view:{view}"))
                .execute(&pool)
                .await?;
            run().await
        };
        // Slack refuses every edit of the card: the setup runs once, and its one reply waits
        // for the card.
        fixture.edits_refused.store(true, SeqCst);
        submit("V8", Some("6.0"), owner.id).await?;
        run().await?;
        assert_eq!((added(), replies().len()), (1, 0));
        fixture.edits_refused.store(false, SeqCst);
        again("V8").await?;
        assert!(edits()[0].contains("Set up by <@U1>"));
        assert_eq!((added(), replies().len()), (0, 1));

        // The same after a failure: the button is back before the reply names it.
        fixture.signals_down.store(true, SeqCst);
        fixture.edits_refused.store(true, SeqCst);
        submit("V10", Some("7.0"), owner.id).await?;
        run().await?;
        assert!(replies().is_empty());
        fixture.edits_refused.store(false, SeqCst);
        again("V10").await?;
        let shown = edits();
        assert!(shown.len() == 1 && buttons(&shown[0]), "{shown:?}");
        let sent = replies();
        assert!(sent.len() == 1 && sent[0].contains(PRESS_AGAIN), "{sent:?}");

        // Still refused on the last try: the reply comes without naming the button.
        fixture.edits_refused.store(true, SeqCst);
        submit("V11", Some("7.5"), owner.id).await?;
        sqlx::query("UPDATE chat_events SET attempts=$1 WHERE event_id='view:V11'")
            .bind(worker::MAX_ATTEMPTS - 1)
            .execute(&pool)
            .await?;
        run().await?;
        let sent = replies();
        assert!(
            sent.len() == 1 && sent[0].contains("Ask me again") && !sent[0].contains(PRESS_AGAIN),
            "{sent:?}"
        );
        fixture.edits_refused.store(false, SeqCst);
        fixture.signals_down.store(false, SeqCst);
        assert_eq!(added(), 0);

        // An older Studio, which takes no card, added the application and stopped before the
        // reply: neither another form from the card nor the retry adds a second one.
        submit("V12", Some("8.0"), owner.id).await?;
        run().await?;
        assert_eq!((added(), edits().len(), replies().len()), (1, 2, 1));
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM telemetry_setups WHERE operation=$1")
            .bind(format!("slack-telemetry:{install}:view:V12"))
            .fetch_one(&pool)
            .await?;
        assert_eq!(kept, 1, "the operation older versions use");
        sqlx::query("UPDATE chat_events SET envelope=envelope-'telemetryCard'-'receipt'-'receiptTarget' WHERE event_id='view:V12'")
            .execute(&pool)
            .await?;
        submit("V13", Some("8.0"), owner.id).await?;
        run().await?;
        assert!(replies()[0].contains("already submitted the form from this card"));
        sqlx::query("UPDATE chat_events SET state='queued' WHERE event_id='view:V12'")
            .execute(&pool)
            .await?;
        again("V12").await?;
        assert!(edits().last().is_some_and(|edit| edit.contains("Set up by <@U1>")));
        assert_eq!((added(), replies().len()), (0, 1));

        // A form opened before forms carried the card.
        submit("V9", None, owner.id).await?;
        run().await?;
        assert!(edits().is_empty());
        assert_eq!((added(), replies().len()), (1, 1));
        let unfinished: i64 =
            sqlx::query_scalar("SELECT count(*) FROM chat_events WHERE state NOT IN ('done','ignored')")
                .fetch_one(&pool)
                .await?;
        assert_eq!(unfinished, 0);

        // The application was added and its repository already exports telemetry: no thread yet.
        let setup: Uuid = sqlx::query_scalar(
            "UPDATE telemetry_setups SET repository='o/shop' WHERE operation=$1 RETURNING id",
        )
        .bind(operation(install, "view:V9"))
        .fetch_one(&pool)
        .await?;
        connect("shop").await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U2',$3,$4)")
            .bind(Uuid::new_v4())
            .bind(install)
            .bind(editor.actor_id)
            .bind(editor.id)
            .execute(&pool)
            .await?;
        let slack = crate::chat::install(&state, install).await?.expect("install");
        post_reply(&state, &slack, "view:V9", "C1", "1.1", "Added noodler.").await?;
        assert!(replies()[0].contains(OPEN_THREAD), "a retried reply keeps its button");

        let raw = json!({"team":{"id":"T1"},"channel":{"id":"C1"},
            "message":{"ts":"9.0","thread_ts":"1.1","text":"Added noodler.","blocks":[
                {"type":"markdown","text":"Added noodler."},
                {"type":"actions","elements":[button("Open a thread", OPEN_THREAD, &setup.to_string())]}]},
            "actions":[{"value":setup.to_string()}]});
        // Signals' own "Telemetry investigations" thread comes with the first application.
        let threads = async || -> anyhow::Result<i64> {
            Ok(sqlx::query_scalar("SELECT count(*) FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.project_id=$1 AND t.title LIKE 'Send % errors to %'")
                .bind(project)
                .fetch_one(&pool)
                .await?)
        };
        act(&state, &slack, "U2", OPEN_THREAD, &raw).await?;
        assert!(replies()[0].contains("Only a project admin can set this up."));
        assert_eq!((threads().await?, edits().len()), (0, 0));

        // Two presses at once open one thread, and both messages link to it. So does a third,
        // from the other message.
        let press = || act(&state, &slack, "U1", OPEN_THREAD, &raw);
        let (one, two) = tokio::join!(press(), press());
        one?;
        two?;
        press().await?;
        assert_eq!(threads().await?, 1);
        let thread = setups::by_id(&state, setup).await?.expect("setup").thread.expect("thread");
        let shown = edits();
        assert_eq!(shown.len(), 3, "{shown:?}");
        assert!(shown.iter().all(|edit| edit.contains(&thread.to_string())
            && !edit.contains(OPEN_THREAD)), "{shown:?}");
        assert!(replies().is_empty());

        // The 24-hour message is built anew, not from the blocks of the click. An edit Slack
        // refuses still leaves the link in the thread.
        let mut late = raw.clone();
        late["actions"][0]["block_id"] = json!(watch::BLOCK);
        act(&state, &slack, "U1", OPEN_THREAD, &late).await?;
        let shown = edits();
        assert!(shown.len() == 1 && shown[0].contains(CHECK) && shown[0].contains(REVOKE)
            && shown[0].contains(&thread.to_string()) && !shown[0].contains(OPEN_THREAD), "{shown:?}");
        fixture.edits_refused.store(true, SeqCst);
        act(&state, &slack, "U1", OPEN_THREAD, &late).await?;
        fixture.edits_refused.store(false, SeqCst);
        assert!(replies()[0].contains(&thread.to_string()));

        // Revoked by another admin while the thread's work starts: the message gets no buttons.
        let reset = "UPDATE telemetry_setups SET thread_id=NULL,revoked_at=NULL WHERE id=$1";
        sqlx::query(reset).bind(setup).execute(&pool).await?;
        sqlx::raw_sql("CREATE FUNCTION revoke_now() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.revoked_at=now(); RETURN NEW; END'; \
            CREATE TRIGGER revoke_now BEFORE UPDATE OF thread_id ON telemetry_setups FOR EACH ROW WHEN (NEW.thread_id IS NOT NULL) EXECUTE FUNCTION revoke_now()")
            .execute(&pool)
            .await?;
        act(&state, &slack, "U1", OPEN_THREAD, &late).await?;
        sqlx::raw_sql("DROP TRIGGER revoke_now ON telemetry_setups").execute(&pool).await?;
        let shown = edits();
        assert!(shown.len() == 1 && shown[0].contains(&thread.to_string())
            && !shown[0].contains(CHECK) && !shown[0].contains(REVOKE), "{shown:?}");

        // Revoked while a press waits for the setup's lock: nothing opens, and no buttons.
        sqlx::query(reset).bind(setup).execute(&pool).await?;
        let mut held = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("telemetry-setup-thread:{setup}"))
            .execute(&mut *held)
            .await?;
        let revoke = async {
            while !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pg_locks l JOIN pg_stat_activity a USING (pid) WHERE l.locktype='advisory' AND NOT l.granted AND a.datname=current_database())")
                .fetch_one(&pool)
                .await?
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            setups::mark_revoked(&state, setup).await?;
            held.commit().await?;
            anyhow::Ok(())
        };
        let (pressed, revoked) = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            async { tokio::join!(act(&state, &slack, "U1", OPEN_THREAD, &late), revoke) },
        )
        .await?;
        pressed?;
        revoked?;
        let shown = edits();
        assert!(shown.len() == 1 && shown[0].contains("was revoked, so I opened no thread")
            && !shown[0].contains(CHECK) && !shown[0].contains(REVOKE), "{shown:?}");
        assert!(setups::by_id(&state, setup).await?.expect("setup").thread.is_none());

        // Revoked since: nothing opens.
        press().await?;
        let shown = edits();
        assert!(shown.len() == 1 && shown[0].contains("was revoked, so I opened no thread"), "{shown:?}");
        assert_eq!(threads().await?, 1);

        // The project has repositories now. A form without one, from before they were connected,
        // and one with a repository that is gone add nothing and say what to do. A chosen one
        // is used.
        connect("a-library").await?;
        let choose = async |view: &str, repository: Value| -> anyhow::Result<()> {
            submit(view, Some("9.5"), owner.id).await?;
            sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{fields,repository}',$2) WHERE event_id=$1")
                .bind(format!("view:{view}"))
                .bind(repository)
                .execute(&pool)
                .await?;
            run().await
        };
        choose("V20", Value::Null).await?;
        let sent = replies();
        assert!(sent[0].contains("has a connected repository now"), "{sent:?}");
        assert_eq!((added(), edits().len()), (0, 0), "the card keeps its buttons");
        choose("V21", json!("o/gone")).await?;
        let sent = replies();
        assert!(
            sent[0].contains("no longer connected") && sent[0].contains("/source"),
            "{sent:?}"
        );
        assert_eq!((added(), edits().len()), (0, 0));
        // The editor, now an admin, may read the code here, but not in the project the
        // repository moves from.
        let granted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Admin'")
            .bind(Uuid::new_v4()).bind(owner.org_id).bind(project).bind(editor.actor_id).execute(&pool).await?;
        assert_eq!(granted.rows_affected(), 1);
        sqlx::query("UPDATE provider_connections SET tenant_id=$1,public_config=jsonb_build_object('remote',$2::text) WHERE id=(SELECT id FROM our_git_repositories WHERE full_name='o/a-library')")
            .bind(studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").unwrap_or_default())
            .bind(format!("{url}/git/o/a-library.git"))
            .execute(&pool)
            .await?;
        let may = async |actor: Uuid, repo: &str| {
            may_read(&state, actor, owner.org_id, project, repo).await
        };
        assert!(may(editor.actor_id, "o/a-library").await?);
        assert!(!may(owner.actor_id, "o/gone").await?);
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Private','private')")
            .bind(other).bind(owner.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other).bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
        sqlx::query("UPDATE our_git_repositories SET access_project_id=$1 WHERE full_name='o/a-library'")
            .bind(other).execute(&pool).await?;
        assert!(may(owner.actor_id, "o/a-library").await?);
        assert!(!may(editor.actor_id, "o/a-library").await?);
        choose("V22", json!("o/a-library")).await?;
        assert_eq!(added(), 1);
        let sent = replies();
        assert!(sent[0].contains("I could not check `a-library` for OpenTelemetry code."), "{sent:?}");
        let used: Option<String> =
            sqlx::query_scalar("SELECT repository FROM telemetry_setups WHERE operation=$1")
                .bind(operation(install, "view:V22"))
                .fetch_one(&pool)
                .await?;
        assert_eq!(used.as_deref(), Some("o/a-library"));
        assert_eq!(threads().await?, 2, "its code cannot be read, so a thread checks first");
        let reads = || fixture.git_reads.swap(0, SeqCst);
        assert!(reads() > 0, "the owner may read it, so it was asked");

        // The editor submits the same form: the same reply, and the repository is never asked.
        submit("V23", Some("9.8"), editor.id).await?;
        sqlx::query("UPDATE chat_events SET envelope=jsonb_set(jsonb_set(envelope,'{fields,repository}','\"o/a-library\"'),'{form,user}','\"U2\"') WHERE event_id='view:V23'")
            .execute(&pool)
            .await?;
        run().await?;
        assert_eq!((added(), reads()), (1, 0));
        let sent = replies();
        assert!(sent[0].contains("I could not check `a-library` for OpenTelemetry code."), "{sent:?}");

        // Both incident choices: on as the person who submitted, who alone reads it. The
        // application's reply is the usual one.
        let edit_form = async |view: &str, change: Value| -> anyhow::Result<()> {
            sqlx::query("UPDATE chat_events SET envelope=jsonb_set(jsonb_set(envelope,'{fields,incidents}',$2),'{form,request,TelemetrySetUp,source}',$3) WHERE event_id=$1")
                .bind(format!("view:{view}"))
                .bind(&change["incidents"])
                .bind(&change["source"])
                .execute(&pool)
                .await?;
            Ok(())
        };
        let handoff = async || -> anyhow::Result<Option<(Uuid, bool)>> {
            Ok(sqlx::query_as("SELECT updated_by,start_work FROM signals_discovery_settings WHERE project_id=$1")
                .bind(project)
                .fetch_optional(&pool)
                .await?)
        };
        edits();
        replies();
        assert_eq!(handoff().await?, None, "the forms before chose nothing");
        let both = json!({"analyze":true,"fix":true});
        submit("V30", Some("9.6"), owner.id).await?;
        sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{fields,repository}','\"o/a-library\"') WHERE event_id='view:V30'")
            .execute(&pool)
            .await?;
        edit_form("V30", json!({"incidents":both,"source":["C1","1.1"]})).await?;
        run().await?;
        assert_eq!(handoff().await?, Some((owner.actor_id, true)));
        let sent = replies();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(
            sent[0].contains("channelU1") && sent[0].contains("starts work on fixes"),
            "{sent:?}"
        );
        assert!(
            sent[1].contains("channelC1") && !sent[1].contains("incidents in"),
            "{sent:?}"
        );
        assert_eq!(added(), 1);

        // Turned off since: the same form, tried again, does not turn it on.
        sqlx::query("DELETE FROM signals_discovery_settings WHERE project_id=$1")
            .bind(project)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE chat_events SET state='queued',envelope=envelope-'receipt'-'receiptTarget' WHERE event_id='view:V30'")
            .execute(&pool)
            .await?;
        again("V30").await?;
        assert_eq!((handoff().await?, added()), (None, 0));
        assert!(replies()[0].contains("did not turn on"));

        // In a direct message there is one reply, with the line in it.
        submit("V31", Some("9.7"), owner.id).await?;
        sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{fields,repository}','\"o/a-library\"') WHERE event_id='view:V31'")
            .execute(&pool)
            .await?;
        edit_form("V31", json!({"incidents":{"analyze":true,"fix":false},"source":["D1","1.1"]})).await?;
        run().await?;
        assert_eq!(handoff().await?, Some((owner.actor_id, false)));
        let sent = replies();
        assert!(
            sent.len() == 1 && sent[0].contains("now analyzes new production incidents"),
            "{sent:?}"
        );

        // The reply says who the alerts reach now. The editor, linked and an adder, is one of them.
        let people = crate::chat::incident_notice::recipient_names(&pool, owner.org_id, project).await?;
        assert_eq!(people.len(), 2, "{people:?}");
        sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C7','secret-ops')")
            .bind(install).bind(project).execute(&pool).await?;
        let telemetry_page = format!("/#settings/projects/{project}/telemetry)");
        let told = async |view: &str, place: &str, environment: &str| -> anyhow::Result<String> {
            submit(view, None, owner.id).await?;
            sqlx::query("UPDATE chat_events SET envelope=jsonb_set(jsonb_set(jsonb_set(envelope,'{fields,repository}','\"o/a-library\"'),'{fields,environment}',to_jsonb($2::text)),'{form,request,TelemetrySetUp,source}',$3) WHERE event_id=$1")
                .bind(format!("view:{view}"))
                .bind(environment)
                .bind(json!([place, "1.1"]))
                .execute(&pool)
                .await?;
            run().await?;
            let sent = replies();
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].contains("Two steps left") && sent[0].contains("I'll reply here when"), "{sent:?}");
            Ok(sent[0].clone())
        };
        let direct = told("V40", "D1", "production").await?;
        assert!(direct.contains(&format!("DM {} and {} and post in #secret-ops. Change this in", people[0], people[1])), "{direct}");
        assert!(direct.contains(&telemetry_page), "{direct}");
        let shared = told("V41", "C1", "production").await?;
        assert!(shared.contains("send a direct message to 2 people and post in the project's incident channel. Change"), "{shared}");
        assert!(shared.contains(&telemetry_page), "{shared}");
        assert!(!shared.contains("secret-ops") && people.iter().all(|name| !shared.contains(name.as_str())), "{shared}");
        let staging = told("V42", "D1", "staging").await?;
        assert!(staging.contains("Incidents in staging show on [Signals]"), "{staging}");
        assert!(!staging.contains("When errors repeat"), "{staging}");
        sqlx::query("DELETE FROM chat_project_channels").execute(&pool).await?;
        sqlx::query("INSERT INTO telemetry_incident_destinations(project_id,notify_admins,notify_adders) VALUES($1,false,false)")
            .bind(project).execute(&pool).await?;
        let nobody = told("V43", "D1", "production").await?;
        assert!(nobody.contains("but nobody gets a message about it now. Choose who is told in"), "{nobody}");
        assert!(!nobody.contains("its own alerts"), "{nobody}");
        sqlx::query("UPDATE telemetry_incident_destinations SET routes=$1")
            .bind(json!([{"service": "jobs", "people": [owner.actor_id], "channel": false}]))
            .execute(&pool)
            .await?;
        let routed = told("V45", "D1", "production").await?;
        assert!(routed.contains("A service with its own alerts tells the people chosen for it instead."), "{routed}");
        // The list cannot be read: the application is added and its reply goes out without the line.
        sqlx::query("ALTER TABLE telemetry_incident_destinations RENAME TO unreadable").execute(&pool).await?;
        added();
        let unread = told("V44", "D1", "production").await?;
        assert!(!unread.contains("open an incident") && !unread.contains("nobody"), "{unread}");
        assert_eq!(added(), 1);
        Ok(())
    })
    .await;
    server.abort();
    result
}
