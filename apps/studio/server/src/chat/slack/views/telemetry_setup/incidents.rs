//! The incident hand-off in the Set it up dialog: the same choices as Settings → Telemetry, with
//! the same checks and writes (`signal_discovery::handoff`). Slack never takes a hand-off over,
//! and only the person who submitted reads how it ended: the channel sees no hand-off state.
use super::*;
use crate::chat::incident_notice::production_environment;
use crate::chat::slack::escaped;
use crate::signal_discovery::handoff::{self, Saved};

/// Both choices, or only Start work under a hand-off the person already runs. Two ids, so Start
/// work alone never reads as a wish to turn the analysis on.
const BOTH: &str = "incidents";
const FIX_ONLY: &str = "fixes";
const ANALYZE: &str = "analyze";
const FIX: &str = "fix";
/// The dialog's hand-off blocks: the two inputs, or a line whose id starts with this. A new
/// environment replaces them ([`swap`]).
const LINE: &str = "incidents:";
/// How many people the dialog names.
const NAMED: i64 = 2;
const PRODUCTION_ONLY: &str = "Only incidents of production applications are analyzed.";

fn choice(value: &str, label: &str, description: &str) -> Value {
    json!({"text":plain(label),"value":value,"description":plain(description)})
}

fn boxes(id: &str, choices: Vec<Value>) -> Value {
    input(
        "Incidents",
        json!({"type":"checkboxes","action_id":id,"options":choices}),
        true,
    )
}

fn line(mrkdwn: &str) -> Value {
    json!({"type":"context","elements":[{"type":"mrkdwn","text":cut(mrkdwn, 2900)}]})
}

/// What the dialog knows about the project's hand-off when it opens.
pub(super) struct Offer {
    pub saved: Saved,
    /// The reader may turn it on; else who can, at most [`NAMED`].
    pub allowed: Result<(), Vec<String>>,
    /// Source has a repository for work to start in.
    pub source: bool,
}

/// The dialog's hand-off blocks for an application in `environment`. A read that fails never
/// stops the application: the person gets the link to Settings.
pub(super) async fn blocks(
    state: &AppState,
    grant: &Grant,
    project: &str,
    environment: &str,
) -> Vec<Value> {
    if !production_environment(environment) {
        return named(vec![line(PRODUCTION_ONLY)]);
    }
    let offer = async {
        Ok::<_, AppError>(Offer {
            saved: handoff::saved(state, grant.org_id, grant.project_id).await?,
            allowed: if handoff::may_run(state, grant.org_id, grant.project_id, grant.actor_id)
                .await?
            {
                Ok(())
            } else {
                Err(telemetry::names_with(
                    &state.pool,
                    grant.org_id,
                    grant.project_id,
                    &handoff::TURN_ON,
                    NAMED,
                )
                .await)
            },
            source: handoff::source_selected(state, grant.org_id, grant.project_id).await?,
        })
    }
    .await;
    let settings = telemetry::telemetry_link(state, grant.project_id);
    named(match offer {
        Ok(offer) => offered(
            &offer,
            grant.actor_id,
            project,
            &settings,
            &source_link(state, grant.project_id),
        ),
        Err(error) => {
            tracing::warn!(project = %grant.project_id, %error, "Slack telemetry dialog could not read the incident hand-off");
            vec![line(&format!(
                "To have new incidents analyzed, open <{settings}|Incident hand-off>."
            ))]
        }
    })
}

/// Gives each line an id, so [`swap`] finds it.
fn named(mut blocks: Vec<Value>) -> Vec<Value> {
    for (n, block) in blocks.iter_mut().enumerate() {
        if block["block_id"].is_null() {
            block["block_id"] = json!(format!("{LINE}{n}"));
        }
    }
    blocks
}

/// The open dialog's blocks with `new` in place of its hand-off blocks.
pub(super) fn swap(blocks: &[Value], new: Vec<Value>) -> Vec<Value> {
    let ours = |block: &Value| {
        block["block_id"]
            .as_str()
            .is_some_and(|id| id == BOTH || id == FIX_ONLY || id.starts_with(LINE))
    };
    let at = blocks.iter().position(ours).unwrap_or(blocks.len());
    let mut kept: Vec<Value> = blocks
        .iter()
        .filter(|block| !ours(block))
        .cloned()
        .collect();
    kept.splice(at..at, new);
    kept
}

pub(super) fn offered(
    offer: &Offer,
    reader: Uuid,
    project: &str,
    settings: &str,
    source: &str,
) -> Vec<Value> {
    let project = escaped(project);
    let settings = format!("<{settings}|Incident hand-off>");
    let already = format!("{PRODUCT_NAME} already analyzes new production incidents in {project}");
    let fix = |description: &str| choice(FIX, "Start work on a fix", description);
    let no_source = || {
        line(&format!(
            "To start work on fixes too, first select a repository in <{source}|Source>."
        ))
    };
    match &offer.saved {
        Saved::Operator => vec![line(&format!(
            "{already}. This installation manages it. See {settings}."
        ))],
        Saved::On { by, name, .. } if *by != reader => vec![line(&format!(
            "{already}, as {}. See {settings}.",
            escaped(name)
        ))],
        Saved::On {
            start_work: true, ..
        } => vec![line(&format!(
            "{already} and starts work on fixes, as you. See {settings}."
        ))],
        Saved::On { .. } if offer.allowed.is_err() => {
            vec![line(&format!("{already}, as you. See {settings}."))]
        }
        Saved::On { .. } if !offer.source => {
            vec![line(&format!("{already}, as you.")), no_source()]
        }
        Saved::On { .. } => vec![
            line(&format!("{already}, as you.")),
            boxes(
                FIX_ONLY,
                vec![fix("Work starts as you. A person merges the change.")],
            ),
        ],
        Saved::Off => {
            if let Err(people) = &offer.allowed {
                let ask = if people.is_empty() {
                    format!("Ask a project admin to turn it on in {settings}.")
                } else {
                    format!("{} can turn it on in {settings}.", escaped(&names(people)))
                };
                return vec![line(&format!(
                    "You can't turn on incident analysis here. It needs permission to create threads and run agents. {ask}"
                ))];
            }
            let mut choices = vec![choice(
                ANALYZE,
                "Analyze new incidents",
                "Hamster analyzes production incidents with your project access.",
            )];
            if offer.source {
                choices.push(fix(
                    "Needs the choice above. Work starts as you. A person merges the change.",
                ));
            }
            let mut blocks = vec![
                boxes(BOTH, choices),
                line(&format!(
                    "These apply to every production application in {project}, not only this one."
                )),
            ];
            if !offer.source {
                blocks.push(no_source());
            }
            blocks
        }
    }
}

/// What the person chose, as the queued form keeps it. A form from before these choices chose
/// neither.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Chosen {
    #[serde(default)]
    pub analyze: bool,
    #[serde(default)]
    pub fix: bool,
}

pub(super) fn chosen(
    values: &Value,
    environment: &str,
) -> Result<Chosen, (&'static str, &'static str)> {
    let has = |id: &str, value: &str| {
        values[id][id]["selected_options"]
            .as_array()
            .is_some_and(|all| all.iter().any(|option| option["value"] == value))
    };
    // A dialog still showing the choices: say so rather than turn on, or drop, what was chosen.
    if !production_environment(environment) {
        for (id, value) in [(BOTH, ANALYZE), (BOTH, FIX), (FIX_ONLY, FIX)] {
            if has(id, value) {
                return Err((
                    id,
                    "Only production applications are analyzed. Clear this choice.",
                ));
            }
        }
    }
    let analyze = has(BOTH, ANALYZE);
    if has(BOTH, FIX) && !analyze {
        return Err((
            BOTH,
            "Also choose Analyze new incidents to start work on a fix.",
        ));
    }
    Ok(Chosen {
        analyze,
        fix: has(BOTH, FIX) || has(FIX_ONLY, FIX),
    })
}

/// Turns on what the person chose, once per form, and says what is true then. A form retried
/// later turns nothing on: the person can have turned it off since. Never an error: the
/// application is already added.
pub(super) async fn apply(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    chosen: Chosen,
    project: &str,
) -> Option<String> {
    if chosen == Chosen::default() {
        return None;
    }
    let (actor, org, id) = (grant.actor_id, grant.org_id, grant.project_id);
    let first = sqlx::query(
        "UPDATE chat_events SET envelope=envelope||'{\"incidentsTried\":true}'::jsonb \
         WHERE install_id=$1 AND event_id=$2 AND NOT envelope ? 'incidentsTried'",
    )
    .bind(install.id)
    .bind(event_id)
    .execute(&state.pool)
    .await
    .map(|done| done.rows_affected() == 1);
    let tried = async {
        if !first? {
            return Ok(());
        }
        if chosen.analyze {
            handoff::enable(state, actor, org, id, false).await?;
        }
        if chosen.fix {
            handoff::start_work(state, actor, org, id, true).await?;
        }
        Ok::<_, AppError>(())
    };
    if let Err(error) = tried.await {
        tracing::warn!(project = %id, %error, "incident hand-off not turned on from Slack");
    }
    let now = async {
        Ok::<_, AppError>((
            handoff::saved(state, org, id).await?,
            handoff::source_selected(state, org, id).await?,
        ))
    };
    let now = now
        .await
        .inspect_err(|error| tracing::warn!(project = %id, %error, "incident hand-off not read"));
    Some(outcome(
        chosen,
        now.ok(),
        actor,
        project,
        &telemetry::telemetry_link(state, id),
        &source_link(state, id),
    ))
}

/// Keeps the line until [`tell`] sends it, so a retried reply still tells the person.
pub(super) async fn keep(
    state: &AppState,
    install: &Install,
    event_id: &str,
    line: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_events SET envelope=envelope||jsonb_build_object('incidentsLine',$3::text) \
         WHERE install_id=$1 AND event_id=$2",
    )
    .bind(install.id)
    .bind(event_id)
    .bind(line)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Sends the kept line to the person who submitted, in their direct message with the app. A
/// failure is logged: the application's reply matters more.
pub(super) async fn tell(state: &AppState, install: &Install, event_id: &str) {
    let sent = async {
        let kept: Option<(String, String)> = sqlx::query_as(
            "SELECT envelope#>>'{form,user}',envelope->>'incidentsLine' FROM chat_events \
             WHERE install_id=$1 AND event_id=$2 AND envelope ? 'incidentsLine'",
        )
        .bind(install.id)
        .bind(event_id)
        .fetch_optional(&state.pool)
        .await?;
        let Some((user, line)) = kept else {
            return Ok(());
        };
        crate::chat::slack::post_direct(&install.token, &user, &line).await?;
        sqlx::query(
            "UPDATE chat_events SET envelope=envelope-'incidentsLine' WHERE install_id=$1 AND event_id=$2",
        )
        .bind(install.id)
        .bind(event_id)
        .execute(&state.pool)
        .await?;
        Ok::<_, AppError>(())
    };
    if let Err(error) = sent.await {
        tracing::warn!(install = %install.id, %event_id, %error, "incident hand-off result not sent");
    }
}

/// The line for the person who submitted, from the state after the attempt.
pub(super) fn outcome(
    chosen: Chosen,
    now: Option<(Saved, bool)>,
    actor: Uuid,
    project: &str,
    settings: &str,
    source: &str,
) -> String {
    let project = crate::chat::media::escape(project);
    let settings = format!("[Incident hand-off]({settings})");
    let analyzes = format!("{PRODUCT_NAME} now analyzes new production incidents in {project}");
    let Some((saved, has_source)) = now else {
        return format!(
            "The application is added, but {PRODUCT_NAME} could not check incident analysis. See {settings}."
        );
    };
    let start_work = match saved {
        Saved::Off if chosen.analyze => {
            return format!(
                "The application is added, but incident analysis did not turn on. Turn it on in {settings}."
            );
        }
        Saved::Off => false,
        Saved::On { by, start_work, .. } if by == actor => start_work,
        Saved::On { .. } | Saved::Operator => {
            return format!(
                "Incident analysis was already on in {project}, so I changed nothing. See {settings}."
            );
        }
    };
    match (chosen.analyze, chosen.fix) {
        (true, false) => format!("{analyzes}. See {settings}."),
        (true, true) if start_work => format!(
            "{analyzes} and starts work on fixes. A person still merges each change. See {settings}."
        ),
        (true, true) if !has_source => format!(
            "{analyzes}. Work on fixes is off until you select a repository in [Source]({source}). Then turn on Start work in {settings}."
        ),
        (true, true) => {
            format!("{analyzes}. Starting work on fixes did not turn on. Turn it on in {settings}.")
        }
        (false, _) if start_work => format!(
            "{PRODUCT_NAME} now starts work on fixes for production incidents in {project}. A person still merges each change. See {settings}."
        ),
        (false, _) => {
            format!("Starting work on fixes did not turn on. Turn it on in {settings}.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Uuid = Uuid::from_u128(1);

    fn on(by: Uuid, start_work: bool) -> Saved {
        Saved::On {
            by,
            name: "Ana".into(),
            start_work,
        }
    }

    /// The choices the dialog offers, and its words.
    fn dialog(
        saved: Saved,
        allowed: Result<(), Vec<String>>,
        source: bool,
    ) -> (Vec<String>, String) {
        let offer = Offer {
            saved,
            allowed,
            source,
        };
        let blocks = offered(&offer, ME, "Payments", "https://h/t", "https://h/s");
        let choices = blocks
            .iter()
            .flat_map(|block| {
                block["element"]["options"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .map(|option| {
                // Slack refuses the whole dialog over 75 characters.
                for text in [&option["text"]["text"], &option["description"]["text"]] {
                    assert!(text.as_str().unwrap().chars().count() <= 75, "{text}");
                }
                option["value"].as_str().unwrap().to_owned()
            })
            .collect();
        for block in &blocks {
            assert!(
                block["element"]["initial_options"].is_null(),
                "off at first"
            );
        }
        (choices, json!(blocks).to_string())
    }

    #[test]
    fn the_dialog_offers_only_what_the_reader_can_turn_on() {
        assert_eq!(dialog(Saved::Off, Ok(()), true).0, [ANALYZE, FIX]);
        let (choices, text) = dialog(Saved::Off, Ok(()), false);
        assert_eq!(choices, [ANALYZE]);
        assert!(text.contains("https://h/s"), "{text}");
        assert_eq!(dialog(on(ME, false), Ok(()), true).0, [FIX]);
        for (saved, allowed, source) in [
            (Saved::Off, Err(vec!["Ana".into(), "Ben".into()]), true),
            (Saved::Off, Err(vec![]), true),
            (Saved::Operator, Ok(()), true),
            (on(Uuid::from_u128(2), false), Ok(()), true),
            (on(ME, true), Ok(()), true),
            (on(ME, false), Ok(()), false),
            (on(ME, false), Err(vec![]), true),
        ] {
            let (choices, text) = dialog(saved, allowed, source);
            assert!(choices.is_empty(), "{text}");
        }
        let (_, text) = dialog(Saved::Off, Err(vec!["Ana".into(), "Ben".into()]), true);
        assert!(text.contains("Ana or Ben can turn it on"), "{text}");
    }

    #[test]
    fn a_fix_needs_the_analysis() {
        let picked = |id: &str, values: &[&str]| {
            let options: Vec<Value> = values.iter().map(|v| json!({"value": v})).collect();
            chosen(
                &json!({id: {id: {"selected_options": options}}}),
                "production",
            )
        };
        let both = |analyze, fix| Ok(Chosen { analyze, fix });
        assert_eq!(chosen(&json!({}), "production"), both(false, false));
        assert_eq!(picked(BOTH, &[]), both(false, false));
        assert_eq!(picked(BOTH, &[ANALYZE]), both(true, false));
        assert_eq!(picked(BOTH, &[ANALYZE, FIX]), both(true, true));
        assert_eq!(picked(FIX_ONLY, &[FIX]), both(false, true));
        assert_eq!(picked(BOTH, &[FIX]).unwrap_err().0, BOTH);
    }

    #[test]
    fn another_environment_has_one_line_and_turns_nothing_on() {
        let picked = |id: &str, value: &str| {
            chosen(
                &json!({id: {id: {"selected_options": [{"value": value}]}}}),
                "staging",
            )
        };
        assert_eq!(picked(BOTH, ANALYZE).unwrap_err().0, BOTH);
        assert_eq!(picked(FIX_ONLY, FIX).unwrap_err().0, FIX_ONLY);
        assert_eq!(chosen(&json!({}), "staging"), Ok(Chosen::default()));

        let ids = |blocks: &[Value]| -> Vec<String> {
            blocks
                .iter()
                .map(|block| block["block_id"].as_str().unwrap_or("-").to_owned())
                .collect()
        };
        let open = [
            json!({"block_id": "name"}),
            boxes(BOTH, vec![]),
            json!({"block_id": "incidents:1"}),
            json!({}),
        ];
        let off = swap(&open, named(vec![line(PRODUCTION_ONLY)]));
        assert_eq!(ids(&off), ["name", "incidents:0", "-"]);
        let back = swap(&off, named(vec![boxes(BOTH, vec![]), line("All of it")]));
        assert_eq!(ids(&back), ["name", BOTH, "incidents:1", "-"]);
    }

    #[test]
    fn the_result_says_what_is_true_after_the_attempt() {
        let said = |analyze, fix, saved, source| {
            outcome(
                Chosen { analyze, fix },
                Some((saved, source)),
                ME,
                "Payments",
                "https://h/t",
                "https://h/s",
            )
        };
        let other = || on(Uuid::from_u128(2), true);
        for (line, expected) in [
            (said(true, false, on(ME, false), true), "now analyzes"),
            (said(true, true, on(ME, true), true), "starts work on fixes"),
            (
                said(true, true, on(ME, false), false),
                "until you select a repository",
            ),
            (
                said(true, true, on(ME, false), true),
                "fixes did not turn on",
            ),
            (
                said(false, true, on(ME, true), true),
                "now starts work on fixes",
            ),
            (
                said(false, true, on(ME, false), true),
                "fixes did not turn on",
            ),
            (said(false, true, Saved::Off, true), "fixes did not turn on"),
            (
                said(true, true, Saved::Off, true),
                "incident analysis did not turn on",
            ),
            (said(true, true, other(), true), "so I changed nothing"),
            (
                said(false, true, Saved::Operator, true),
                "so I changed nothing",
            ),
        ] {
            assert!(line.contains(expected), "{expected}: {line}");
            assert!(!line.contains("Ana"), "{line}");
        }
    }
}
