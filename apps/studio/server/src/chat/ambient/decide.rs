//! The Tier 2 decision: the questions sent to the decision model, reading its answers, and
//! combining them in code (features/slack-and-teams-team-bots.md §5.2–5.3). Pure, so the rules
//! are tested without a model.
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The cut-offs one provider and model version is tuned to (feature note §6). They belong to the
/// provider's settings, not to this module: a different decision model is calibrated differently.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub engage: f64,
    pub reply: f64,
    /// Tier 1's addressee check. Stored and selected with the others; `chat::addressee` applies it.
    pub addressee: f64,
}
/// `welcome` must put at least this much probability on "somewhat helpful" or better.
const WELCOME_MIN: f64 = 0.6;

/// Pre-filter and gating thresholds for ambient brainstorm-to-thread (`offer_thread`, b2f9c5f0).
pub const OFFER_MIN_SPEAKERS: usize = 2;
pub const OFFER_MIN_TOKENS: usize = 30;
pub const OFFER_P_MIN: f64 = 0.85;
pub const OFFER_WELCOME_MIN: f64 = 0.70;
pub const OFFER_MODE_MIN: f64 = 0.85;

/// A `rel` answer at least this high is needed for a Signals issue to count (feature note
/// §5.3): an issue shares words with a chat by chance more often than a document does.
pub const T_SIGNALS_REL: f64 = 0.85;

/// Where a candidate came from. Each source has its own Studio page and its own relevance bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Knowledge,
    Thread,
    Signals,
}

impl Source {
    /// The name the decision record and the model's request use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Knowledge => "knowledge",
            Self::Thread => "thread",
            Self::Signals => "signals",
        }
    }
}

/// One retrieved item the people might be pointed at.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub source: Source,
    /// `K1`, `K2`… as the model sees it.
    pub label: String,
    pub id: String,
    pub title: String,
    pub kind: String,
    pub standing: String,
    /// The stored status behind a knowledge standing (`retired`, `superseded`…); empty otherwise.
    pub status: String,
    pub snippet: String,
    pub score: f64,
}

/// The shared state: the conversation and the candidate items, as text the model reads.
pub fn state(conversation: &str, candidates: &[Candidate]) -> String {
    if candidates.is_empty() {
        return format!(
            "Conversation in a team chat channel (oldest first; the last lines are new):\n{conversation}\n\nNo existing knowledge, active threads, or Signals issues matched this discussion."
        );
    }
    let items: Vec<String> = candidates
        .iter()
        .map(|c| {
            format!(
                "[{}] {} {} {} ({}): {}. Excerpt: {}",
                c.label,
                c.source.as_str(),
                c.standing,
                c.kind,
                c.id,
                c.title,
                c.snippet
            )
        })
        .collect();
    format!(
        "Conversation in a team chat channel (oldest first; the last lines are new):\n{conversation}\n\nItems from the team's knowledge, active threads and Signals issues:\n{}",
        items.join("\n")
    )
}

/// A question in no provider's wire form; each adapter writes it its own way. Keys are ours and
/// are never sent to the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    YesNo {
        key: String,
        instructions: String,
        /// What true and false mean, when the instructions need them said.
        criteria: Option<(String, String)>,
    },
    Choice {
        key: String,
        instructions: String,
        /// Option id and its description, in order.
        options: Vec<(String, String)>,
    },
    /// Levels from lowest to highest; the answer is a probability per level index.
    Score {
        key: String,
        instructions: String,
        levels: Vec<String>,
    },
}

impl Question {
    pub fn key(&self) -> &str {
        match self {
            Question::YesNo { key, .. }
            | Question::Choice { key, .. }
            | Question::Score { key, .. } => key,
        }
    }
}

/// One answer, normalized: a probability, or a distribution. Every value is finite and in 0..=1.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    YesNo(f64),
    Choice(BTreeMap<String, f64>),
    /// Probability per level index.
    Score(Vec<f64>),
}

pub type Answers = BTreeMap<String, Answer>;

/// The answers as the decision log records them.
pub fn answers_json(answers: &Answers) -> Value {
    let one = |a: &Answer| match a {
        Answer::YesNo(p) => json!({"noul": p}),
        Answer::Choice(p) => json!({"probabilities": p}),
        Answer::Score(p) => json!({"probabilities": p}),
    };
    Value::Object(answers.iter().map(|(k, a)| (k.clone(), one(a))).collect())
}

/// The questions for one burst, keyed as in the feature note. Each answers independently.
pub fn questions(candidates: &[Candidate]) -> Vec<Question> {
    questions_with_offer(candidates, false)
}

/// Like [`questions`], optionally including the brainstorm-to-thread (`offer_thread`) questions
/// when pre-filters pass (b2f9c5f0). When `candidates` is empty and `offer_eligible` is true,
/// only the brainstorm-capture questions are asked.
pub fn questions_with_offer(candidates: &[Candidate], offer_eligible: bool) -> Vec<Question> {
    let yes_no = |key: &str, instructions: &str| Question::YesNo {
        key: key.into(),
        instructions: instructions.into(),
        criteria: None,
    };
    let mut q: Vec<Question> = candidates
        .iter()
        .map(|c| match c.source {
            Source::Signals => Question::YesNo {
                key: format!("rel_{}", c.label.to_lowercase()),
                instructions: format!(
                    "Are the people reporting, investigating, or asking about an actual bug, unexpected failure, outage, or error symptom that Signals issue {} directly explains?",
                    c.label
                ),
                criteria: Some((
                    "Someone is describing an actual bug, unexpected error, failure, degradation, or incident symptom matching this Signals issue.".into(),
                    "No bug or unexpected failure is being reported (for example a team PSA, planned maintenance, freeze, cutover, deploy, or rollout announcement, status update, or coordination message asking for objections or timing), or it only shares a service or host name.".into(),
                )),
            },
            Source::Knowledge | Source::Thread => Question::YesNo {
                key: format!("rel_{}", c.label.to_lowercase()),
                instructions: format!(
                    "Does item {} directly bear on what the people are discussing right now, such that it would inform their next step?",
                    c.label
                ),
                criteria: Some((
                    "Same subject, and it changes or informs what they are about to do.".into(),
                    "Only shares a keyword, is about a different subject, or the message is a routine team PSA, planned maintenance, cutover, deploy, or rollout announcement.".into(),
                )),
            },
        })
        .collect();
    if !candidates.is_empty() {
        q.push(yes_no("adds_new_info", "Would pointing the people at the relevant items tell them something not already said or linked in the conversation?"));
        q.push(yes_no(
            "seeking_help",
            "Is someone asking a question, stuck, or about to decide something?",
        ));
    }
    q.push(yes_no(
        "social_only",
        "Is the conversation purely social, banter, or logistics unrelated to the team's work?",
    ));
    if offer_eligible {
        q.push(yes_no(
            "new_actionable_idea",
            "Are two or more teammates converging on a concrete new feature, bug fix, or decision that would benefit from being tracked as a work thread?",
        ));
        q.push(yes_no(
            "ready_to_capture",
            "Has the discussion reached enough clarity to summarize a short title and goal without interrupting mid-thought?",
        ));
    }
    q.push(Question::Score {
        key: "welcome".into(),
        instructions: "How would the participants feel about a short note from the team assistant right now? Unsolicited notes on team PSAs, planned maintenance, freeze, cutover, deploy, or rollout announcements, status updates, or coordination messages asking teammates for objections or timing are unwelcome interruptions."
            .into(),
        levels: [
            "Annoyed or interrupted",
            "Indifferent",
            "Somewhat helpful",
            "Clearly grateful",
        ]
        .map(String::from)
        .to_vec(),
    });
    let mut options: Vec<(String, String)> = Vec::new();
    if !candidates.is_empty() {
        options.push((
            "reply".into(),
            "Post a short threaded note pointing at the relevant item (for Signals issues, only when someone is reporting or investigating an actual bug, unexpected error, outage, or symptom)."
                .into(),
        ));
        options.push((
            "react".into(),
            "Add an emoji only, to signal there is a related item.".into(),
        ));
    }
    if offer_eligible {
        options.push((
            "offer_thread".into(),
            format!(
                "Post a short threaded card offering to start a {} thread and loop in suggested teammates.",
                studio_core::PRODUCT_NAME
            ),
        ));
    }
    options.push((
        "stay_silent".into(),
        "Do nothing (always choose this for team PSAs, planned maintenance, freeze, cutover, deploy, or rollout announcements, status updates, and coordination messages asking teammates for objections or timing)."
            .into(),
    ));
    q.push(Question::Choice {
        key: "mode".into(),
        instructions: "What should the team assistant do now? Stay silent on team PSAs, planned maintenance, freeze, cutover, deploy, or rollout announcements, status updates, and coordination messages asking teammates for objections or timing, even if they mention a service or host name with an open Signals issue. Only cite a Signals issue when someone is reporting or investigating an actual bug, unexpected error, outage, or symptom."
            .into(),
        options,
    });
    q
}

/// What code concludes from the answers.
#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub should_engage: bool,
    pub engage_p: f64,
    /// The mode a channel that posts would use: `reply`, `react`, `offer_thread` or `stay_silent`.
    pub mode: &'static str,
    /// The candidate the post would cite.
    pub best: Option<String>,
    /// Computed `offer_p` when brainstorm-to-thread gating was evaluated.
    pub offer_p: Option<f64>,
}

fn yes(answers: &Answers, key: &str) -> f64 {
    match answers.get(key) {
        Some(Answer::YesNo(p)) => *p,
        _ => 0.0,
    }
}

/// Combines the answers (§5.3). Missing answers count as "no", so a short answer fails closed.
pub fn combine(answers: &Answers, candidates: &[Candidate], t: &Thresholds) -> Verdict {
    combine_with_offer(answers, candidates, t, false)
}

/// Combines the answers with optional `offer_thread` gating (b2f9c5f0).
/// Existing context (`reply` / `react` above threshold) always wins first so a brainstorm that
/// matches an active thread or governing decision never offers a duplicate.
pub fn combine_with_offer(
    answers: &Answers,
    candidates: &[Candidate],
    t: &Thresholds,
    offer_eligible: bool,
) -> Verdict {
    // A Signals issue below its stricter bar counts as "no". A tie keeps the earlier candidate,
    // and retrieval orders knowledge before Signals.
    let best = candidates
        .iter()
        .map(|c| {
            let rel = yes(answers, &format!("rel_{}", c.label.to_lowercase()));
            let rel = if c.source == Source::Signals && rel < T_SIGNALS_REL {
                0.0
            } else {
                rel
            };
            (c, rel)
        })
        .fold(None, |top: Option<(&Candidate, f64)>, next| match top {
            Some(top) if top.1 >= next.1 => Some(top),
            _ => Some(next),
        });
    let best_rel = best.map_or(0.0, |(_, p)| p);
    let engage_p = best_rel * yes(answers, "adds_new_info") * (1.0 - yes(answers, "social_only"));
    let welcome_sum = match answers.get("welcome") {
        Some(Answer::Score(p)) => p.iter().skip(2).take(2).sum::<f64>(),
        _ => 0.0,
    };
    let welcome_ok = welcome_sum >= WELCOME_MIN;
    let p = |m: &str| match answers.get("mode") {
        Some(Answer::Choice(probs)) => probs.get(m).copied().unwrap_or(0.0),
        _ => 0.0,
    };
    let signals_best = best.is_some_and(|(c, p)| p > 0.0 && c.source == Source::Signals);
    let citation_mode = if !candidates.is_empty() && p("reply") >= t.reply {
        "reply"
    } else if !candidates.is_empty() && p("react") >= t.reply && !signals_best {
        // A Signals issue is only ever pointed at in words, never with an emoji alone.
        "react"
    } else {
        "stay_silent"
    };
    let citation_engages = !candidates.is_empty()
        && engage_p >= t.engage
        && welcome_ok
        && citation_mode != "stay_silent";
    let best_id = best.filter(|(_, p)| *p > 0.0).map(|(c, _)| c.id.clone());
    if citation_engages {
        return Verdict {
            should_engage: true,
            engage_p,
            mode: citation_mode,
            best: best_id,
            offer_p: None,
        };
    }
    if offer_eligible {
        let offer_p = yes(answers, "new_actionable_idea")
            * yes(answers, "ready_to_capture")
            * (1.0 - yes(answers, "social_only"));
        let top_mode = match answers.get("mode") {
            Some(Answer::Choice(probs)) => probs
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(k, _)| k.as_str()),
            _ => None,
        };
        let offer_mode_ok = top_mode == Some("offer_thread") && p("offer_thread") >= OFFER_MODE_MIN;
        let offer_engages =
            offer_p >= OFFER_P_MIN && welcome_sum >= OFFER_WELCOME_MIN && offer_mode_ok;
        return Verdict {
            should_engage: offer_engages,
            engage_p: if offer_engages { offer_p } else { engage_p },
            mode: if offer_engages {
                "offer_thread"
            } else {
                "stay_silent"
            },
            best: if offer_engages { None } else { best_id },
            offer_p: Some(offer_p),
        };
    }
    Verdict {
        should_engage: false,
        engage_p,
        mode: "stay_silent",
        best: best_id,
        offer_p: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(label: &str) -> Candidate {
        Candidate {
            source: Source::Knowledge,
            label: label.into(),
            id: format!("doc-{label}"),
            title: "One flow".into(),
            kind: "decision".into(),
            standing: "accepted".into(),
            status: String::new(),
            snippet: "chat_events with a provider value".into(),
            score: 9.0,
        }
    }

    const T: Thresholds = Thresholds {
        engage: 0.75,
        reply: 0.80,
        addressee: 0.70,
    };

    fn answers(rel: f64, new: f64, social: f64, welcome: [f64; 4], reply: f64) -> Answers {
        Answers::from([
            ("rel_k1".into(), Answer::YesNo(0.1)),
            ("rel_k2".into(), Answer::YesNo(rel)),
            ("adds_new_info".into(), Answer::YesNo(new)),
            ("social_only".into(), Answer::YesNo(social)),
            ("welcome".into(), Answer::Score(welcome.to_vec())),
            (
                "mode".into(),
                Answer::Choice(BTreeMap::from([
                    ("reply".into(), reply),
                    ("react".into(), 0.0),
                    ("stay_silent".into(), 1.0 - reply),
                ])),
            ),
        ])
    }

    #[test]
    fn engages_only_when_relevant_new_welcome_and_reply_all_clear() {
        let c = [candidate("K1"), candidate("K2")];
        let yes = combine(
            &answers(0.95, 0.9, 0.05, [0.05, 0.1, 0.45, 0.4], 0.85),
            &c,
            &T,
        );
        assert!(yes.should_engage && yes.mode == "reply");
        assert_eq!(yes.best.as_deref(), Some("doc-K2"));
        // Each gate alone keeps it silent.
        assert!(
            !combine(&answers(0.5, 0.9, 0.05, [0.0, 0.1, 0.5, 0.4], 0.9), &c, &T).should_engage
        );
        assert!(
            !combine(&answers(0.95, 0.9, 0.6, [0.0, 0.1, 0.5, 0.4], 0.9), &c, &T).should_engage
        );
        assert!(
            !combine(&answers(0.95, 0.9, 0.05, [0.3, 0.3, 0.2, 0.2], 0.9), &c, &T).should_engage
        );
        let quiet = combine(&answers(0.95, 0.9, 0.05, [0.0, 0.1, 0.5, 0.4], 0.7), &c, &T);
        assert!(!quiet.should_engage && quiet.mode == "stay_silent");
    }

    fn signals(label: &str) -> Candidate {
        Candidate {
            source: Source::Signals,
            kind: "http.error_rate".into(),
            ..candidate(label)
        }
    }

    fn with_mode(mut a: Answers, reply: f64, react: f64) -> Answers {
        a.insert(
            "mode".into(),
            Answer::Choice(BTreeMap::from([
                ("reply".into(), reply),
                ("react".into(), react),
                ("stay_silent".into(), 0.0),
            ])),
        );
        a
    }

    #[test]
    fn a_signals_issue_needs_the_stricter_relevance_bar() {
        let c = [candidate("K1"), signals("K2")];
        let welcome = [0.0, 0.1, 0.5, 0.4];
        // 0.80 is enough for knowledge but not for an issue: the issue counts as 0, K1 is 0.1.
        let below = combine(&answers(0.80, 0.95, 0.0, welcome, 0.9), &c, &T);
        assert!(!below.should_engage, "{below:?}");
        let at = combine(&answers(0.85, 0.95, 0.0, welcome, 0.9), &c, &T);
        assert!(
            at.should_engage && at.best.as_deref() == Some("doc-K2"),
            "{at:?}"
        );
        // A knowledge document at 0.80 still engages.
        let k = [candidate("K1"), candidate("K2")];
        assert!(combine(&answers(0.80, 0.95, 0.0, welcome, 0.9), &k, &T).should_engage);
    }

    #[test]
    fn a_signals_best_can_reply_but_never_react() {
        let c = [candidate("K1"), signals("K2")];
        let base = answers(0.95, 0.95, 0.0, [0.0, 0.1, 0.5, 0.4], 0.0);
        let react = combine(&with_mode(base.clone(), 0.1, 0.9), &c, &T);
        assert!(
            !react.should_engage && react.mode == "stay_silent",
            "{react:?}"
        );
        assert!(combine(&with_mode(base.clone(), 0.9, 0.0), &c, &T).should_engage);
        // The same answers with a knowledge best may react.
        let k = [candidate("K1"), candidate("K2")];
        assert_eq!(combine(&with_mode(base, 0.1, 0.9), &k, &T).mode, "react");
    }

    #[test]
    fn a_tie_prefers_the_earlier_candidate() {
        let c = [candidate("K1"), signals("K2")];
        let mut a = answers(0.9, 0.9, 0.0, [0.0, 0.1, 0.5, 0.4], 0.9);
        a.insert("rel_k1".into(), Answer::YesNo(0.9));
        assert_eq!(combine(&a, &c, &T).best.as_deref(), Some("doc-K1"));
    }

    #[test]
    fn missing_answers_fail_closed() {
        let v = combine(&Answers::new(), &[candidate("K1")], &T);
        assert!(!v.should_engage && v.mode == "stay_silent" && v.best.is_none());
    }

    #[test]
    fn asks_one_relevance_question_per_candidate() {
        let q = questions(&[candidate("K1"), candidate("K2")]);
        let keys: Vec<_> = q.iter().map(Question::key).collect();
        assert!(keys.contains(&"rel_k1") && keys.contains(&"rel_k2"));
        assert!(q.iter().any(|x| matches!(x, Question::Score { key, levels, .. } if key == "welcome" && levels.len() == 4)));
        assert!(q.iter().any(|x| matches!(x, Question::Choice { key, options, .. } if key == "mode" && options.iter().any(|(k, _)| k == "stay_silent"))));
    }

    #[test]
    fn thresholds_come_from_the_provider_not_this_module() {
        let c = [candidate("K1"), candidate("K2")];
        let a = answers(0.95, 0.9, 0.05, [0.05, 0.1, 0.45, 0.4], 0.85);
        assert!(combine(&a, &c, &T).should_engage);
        let strict = Thresholds { reply: 0.9, ..T };
        assert!(!combine(&a, &c, &strict).should_engage);
        let tight = Thresholds { engage: 0.99, ..T };
        assert!(!combine(&a, &c, &tight).should_engage);
    }

    fn offer_answers(
        idea: f64,
        ready: f64,
        social: f64,
        welcome: [f64; 4],
        offer_mode: f64,
    ) -> Answers {
        Answers::from([
            ("new_actionable_idea".into(), Answer::YesNo(idea)),
            ("ready_to_capture".into(), Answer::YesNo(ready)),
            ("social_only".into(), Answer::YesNo(social)),
            ("welcome".into(), Answer::Score(welcome.to_vec())),
            (
                "mode".into(),
                Answer::Choice(BTreeMap::from([
                    ("offer_thread".into(), offer_mode),
                    ("stay_silent".into(), 1.0 - offer_mode),
                ])),
            ),
        ])
    }

    #[test]
    fn offer_thread_enforces_all_strict_gates() {
        let good = offer_answers(0.96, 0.95, 0.02, [0.05, 0.15, 0.45, 0.35], 0.90);
        let v = combine_with_offer(&good, &[], &T, true);
        assert!(v.should_engage && v.mode == "offer_thread", "{v:?}");
        assert!(v.best.is_none());
        assert!(v.offer_p.unwrap() >= OFFER_P_MIN);

        // Ineligible burst never offers.
        let blocked = combine_with_offer(&good, &[], &T, false);
        assert!(!blocked.should_engage && blocked.mode == "stay_silent");

        // offer_p below 0.85 fails closed (0.90 * 0.90 * 0.98 = 0.7938 < 0.85).
        let low_idea = offer_answers(0.90, 0.90, 0.02, [0.0, 0.1, 0.5, 0.4], 0.90);
        assert!(!combine_with_offer(&low_idea, &[], &T, true).should_engage);

        // social_only drags offer_p below 0.85.
        let social = offer_answers(0.95, 0.95, 0.20, [0.0, 0.1, 0.5, 0.4], 0.90);
        assert!(!combine_with_offer(&social, &[], &T, true).should_engage);

        // welcome < 0.70 (even though >= 0.60 for reply!) fails closed for offer_thread.
        let cool = offer_answers(0.96, 0.95, 0.02, [0.15, 0.20, 0.35, 0.30], 0.90);
        assert!(!combine_with_offer(&cool, &[], &T, true).should_engage);

        // mode P(offer_thread) < 0.85 fails closed.
        let hesitant = offer_answers(0.96, 0.95, 0.02, [0.0, 0.1, 0.5, 0.4], 0.84);
        assert!(!combine_with_offer(&hesitant, &[], &T, true).should_engage);
    }

    #[test]
    fn existing_context_reply_always_wins_over_offer_thread() {
        let c = [candidate("K1"), candidate("K2")];
        let mut a = answers(0.95, 0.92, 0.02, [0.0, 0.1, 0.5, 0.4], 0.85);
        a.insert("new_actionable_idea".into(), Answer::YesNo(0.98));
        a.insert("ready_to_capture".into(), Answer::YesNo(0.98));
        // Even if offer_thread is also present, reply cleared t.reply and engage cleared t.engage.
        a.insert(
            "mode".into(),
            Answer::Choice(BTreeMap::from([
                ("reply".into(), 0.85),
                ("offer_thread".into(), 0.10),
                ("react".into(), 0.0),
                ("stay_silent".into(), 0.05),
            ])),
        );
        let v = combine_with_offer(&a, &c, &T, true);
        assert!(v.should_engage && v.mode == "reply", "{v:?}");
        assert_eq!(v.best.as_deref(), Some("doc-K2"));
        assert!(v.offer_p.is_none());

        // When candidates did NOT clear relevance, offer_thread can win.
        let mut no_overlap = offer_answers(0.96, 0.95, 0.02, [0.0, 0.1, 0.5, 0.4], 0.90);
        no_overlap.insert("rel_k1".into(), Answer::YesNo(0.1));
        no_overlap.insert("rel_k2".into(), Answer::YesNo(0.2));
        no_overlap.insert("adds_new_info".into(), Answer::YesNo(0.2));
        let v2 = combine_with_offer(&no_overlap, &c, &T, true);
        assert!(v2.should_engage && v2.mode == "offer_thread", "{v2:?}");
        assert!(v2.best.is_none());
    }

    #[test]
    fn offer_questions_adapt_to_candidate_presence() {
        let with_c = questions_with_offer(&[candidate("K1")], true);
        let keys: Vec<_> = with_c.iter().map(Question::key).collect();
        assert!(keys.contains(&"rel_k1"));
        assert!(keys.contains(&"new_actionable_idea"));
        assert!(keys.contains(&"ready_to_capture"));
        assert!(with_c.iter().any(|x| matches!(
            x,
            Question::Choice { key, options, .. }
                if key == "mode"
                    && options.iter().any(|(k, _)| k == "reply")
                    && options.iter().any(|(k, _)| k == "offer_thread")
        )));

        let no_c = questions_with_offer(&[], true);
        let keys: Vec<_> = no_c.iter().map(Question::key).collect();
        assert!(!keys.contains(&"adds_new_info"));
        assert!(keys.contains(&"new_actionable_idea"));
        assert!(keys.contains(&"ready_to_capture"));
        assert!(no_c.iter().any(|x| matches!(
            x,
            Question::Choice { key, options, .. }
                if key == "mode"
                    && !options.iter().any(|(k, _)| k == "reply")
                    && options.iter().any(|(k, _)| k == "offer_thread")
                    && options.iter().any(|(k, _)| k == "stay_silent")
        )));
    }

    #[test]
    fn signals_prompt_requires_actual_bug_and_vetoes_team_psas() {
        let q = questions(&[candidate("K1"), signals("K2")]);
        let rel_k2 = q
            .iter()
            .find(|x| x.key() == "rel_k2")
            .expect("Signals relevance question");
        let Question::YesNo {
            instructions,
            criteria: Some((yes_desc, no_desc)),
            ..
        } = rel_k2
        else {
            panic!("expected YesNo with criteria for rel_k2");
        };
        assert!(
            instructions.contains("actual bug") && instructions.contains("symptom"),
            "{instructions}"
        );
        assert!(yes_desc.contains("unexpected error"), "{yes_desc}");
        assert!(
            no_desc.contains("team PSA") && no_desc.contains("planned maintenance"),
            "{no_desc}"
        );
        let mode = q
            .iter()
            .find(|x| x.key() == "mode")
            .expect("mode question");
        let Question::Choice {
            instructions,
            options,
            ..
        } = mode
        else {
            panic!("expected Choice for mode");
        };
        assert!(
            instructions.contains("team PSAs") && instructions.contains("rollout announcements"),
            "{instructions}"
        );
        let silent_desc = options
            .iter()
            .find(|(k, _)| k == "stay_silent")
            .map(|(_, d)| d.as_str())
            .unwrap_or_default();
        assert!(silent_desc.contains("team PSAs"), "{silent_desc}");
    }
}
