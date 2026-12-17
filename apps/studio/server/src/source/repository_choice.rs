//! Which of a project's repositories a delivery's work changes, decided by the team's decision
//! model (Jev) through the model broker instead of by the delivery agent's own model.
//!
//! `delivery_run` asks with `team.source.list` and `choose` (the work, as written) only when a
//! project has more repositories than it checks out by itself. The answer is a `chosen` object
//! beside the list: the repositories the decision model says the work changes, or none and why
//! (`unavailable`). With none, the delivery agent chooses as before. A Studio from before this
//! ignores `choose` and sends no `chosen`, which the agent reads the same way.
//!
//! The key follows the Decisions job (decision 5ddd5d1c): the project's or organization's
//! decision row, then the instance-wide Decisions choice, then the saved organization or instance
//! OpenRouter key, then the broker's own. It is never the member's personal choice, and a chosen
//! key that cannot be used fails the decision instead of falling back to the platform key.
use crate::{
    AppState,
    chat::ambient::{
        decide::{Answer, Answers, Question},
        provider, settings,
    },
};
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

/// The billing receipt's tier for these decisions.
pub(crate) const TIER: &str = "delivery_repository_choice";
/// A repository is chosen when the decision model gives at least this probability that the
/// work changes it.
const MIN_PROBABILITY: f64 = 0.5;
/// The most of the work's text the decision model reads.
const WORK_CHARS: usize = 6_000;
/// The most repositories one decision weighs; a larger project leaves the choice to the agent.
const MAX_REPOSITORIES: usize = 24;

fn key(index: usize) -> String {
    format!("r{index}")
}

/// What the decision model reads: the work and the project's repositories by name.
pub(crate) fn state_text(work: &str, names: &[&str]) -> String {
    let work: String = work.trim().chars().take(WORK_CHARS).collect();
    let listed: Vec<String> = names
        .iter()
        .enumerate()
        .map(|(index, name)| format!("[{}] {name}", key(index)))
        .collect();
    format!(
        "A coding session is about to work on one thread of a software project. It can change \
         code only in the repositories checked out for it.\n\nThe work, as the thread asks it:\n\
         {work}\n\nThe project's repositories:\n{}",
        listed.join("\n")
    )
}

/// One yes or no question per repository, answered in one call.
pub(crate) fn questions(names: &[&str]) -> Vec<Question> {
    names
        .iter()
        .enumerate()
        .map(|(index, name)| Question::YesNo {
            key: key(index),
            instructions: format!(
                "Does this work need to change code, configuration or documents in the repository {name}? \
                 Judge by the products, services and files the work names."
            ),
            criteria: Some((
                format!("The work changes {name}, or cannot be finished without changing it."),
                format!("The work does not touch {name}, or only mentions it."),
            )),
        })
        .collect()
}

/// The indexes the answers choose, in the project's order. Empty when no repository reaches
/// [`MIN_PROBABILITY`] or an answer is missing.
pub(crate) fn chosen(answers: &Answers, count: usize) -> Vec<usize> {
    let mut picked = Vec::new();
    for index in 0..count {
        match answers.get(&key(index)) {
            Some(Answer::YesNo(probability)) if probability.is_finite() => {
                if *probability >= MIN_PROBABILITY {
                    picked.push(index);
                }
            }
            _ => return Vec::new(),
        }
    }
    picked
}

fn unavailable(reason: impl Into<String>) -> Value {
    json!({"repositoryIds": [], "by": null, "unavailable": reason.into()})
}

/// The repositories of `listed` (as `team.source.list` lists them) that `work` changes.
pub(crate) async fn choose(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    work: &str,
    listed: &[Value],
) -> Value {
    let started = Instant::now();
    let result = decide(state, org, project, thread, work, listed).await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(ids) => tracing::info!(
            target: "studio::delivery",
            %thread, decision = TIER, outcome = if ids.is_empty() { "none" } else { "chosen" },
            chosen = ids.len(), offered = listed.len(), elapsed_ms,
            "delivery repository choice decided"
        ),
        Err(reason) => tracing::info!(
            target: "studio::delivery",
            %thread, decision = TIER, outcome = "unavailable", offered = listed.len(), elapsed_ms,
            %reason, "delivery repository choice left to the agent"
        ),
    }
    match result {
        Ok(ids) if ids.is_empty() => {
            unavailable("The decision model did not find a repository this work changes.")
        }
        Ok(ids) => json!({"repositoryIds": ids, "by": "decisions"}),
        Err(reason) => unavailable(reason),
    }
}

async fn decide(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    work: &str,
    listed: &[Value],
) -> Result<Vec<String>, String> {
    if work.trim().is_empty() {
        return Err("No work was named.".into());
    }
    if listed.len() > MAX_REPOSITORIES {
        return Err(format!(
            "The project has more than {MAX_REPOSITORIES} repositories."
        ));
    }
    let ids: Vec<&str> = listed
        .iter()
        .filter_map(|entry| entry["repositoryId"].as_str())
        .collect();
    let names: Vec<&str> = listed
        .iter()
        .filter_map(|entry| entry["fullName"].as_str())
        .collect();
    if ids.len() != listed.len() || names.len() != listed.len() {
        return Err("A repository has no name.".into());
    }
    let resolved = settings::resolve(&state.pool, org, Some(project))
        .await
        .map_err(|failure| format!("The decision model is unavailable: {}", failure.message))?;
    let decision = provider::decide(
        resolved.provider.as_ref(),
        resolved.key.as_ref().map(|key| key.as_str()),
        &state_text(work, &names),
        &questions(&names),
        json!({"organization": org, "project": project, "channel": thread, "tier": TIER}),
    )
    .await
    .map_err(|error| format!("The decision model did not answer: {error}"))?;
    Ok(chosen(&decision.answers, ids.len())
        .into_iter()
        .map(|index| ids[index].to_owned())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(values: &[f64]) -> Answers {
        values
            .iter()
            .enumerate()
            .map(|(index, p)| (key(index), Answer::YesNo(*p)))
            .collect()
    }

    #[test]
    fn chooses_every_repository_at_or_above_the_bar_in_project_order() {
        assert_eq!(chosen(&answers(&[0.9, 0.1, 0.5, 0.49]), 4), vec![0, 2]);
    }

    #[test]
    fn none_above_the_bar_or_a_missing_answer_chooses_nothing() {
        assert!(chosen(&answers(&[0.2, 0.3]), 2).is_empty());
        assert!(chosen(&answers(&[0.9]), 2).is_empty(), "a missing answer");
        assert!(
            chosen(&answers(&[f64::NAN, 0.9]), 2).is_empty(),
            "not a number"
        );
    }

    #[test]
    fn the_state_names_the_work_and_each_repository_by_key() {
        let text = state_text("Fix the Slack bot", &["acme/web", "acme/bot"]);
        assert!(text.contains("Fix the Slack bot"));
        assert!(text.contains("[r0] acme/web\n[r1] acme/bot"));
        let long = "x".repeat(WORK_CHARS + 100);
        assert!(state_text(&long, &["a/b"]).len() < WORK_CHARS + 400);
    }

    #[test]
    fn one_yes_no_question_per_repository() {
        let asked = questions(&["acme/web", "acme/bot"]);
        assert_eq!(asked.len(), 2);
        assert!(
            matches!(&asked[1], Question::YesNo { key, instructions, .. }
            if key == "r1" && instructions.contains("acme/bot"))
        );
    }
}
