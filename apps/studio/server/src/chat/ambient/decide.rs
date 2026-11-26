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
    let yes_no = |key: &str, instructions: &str| Question::YesNo {
        key: key.into(),
        instructions: instructions.into(),
        criteria: None,
    };
    let mut q: Vec<Question> = candidates
        .iter()
        .map(|c| Question::YesNo {
            key: format!("rel_{}", c.label.to_lowercase()),
            instructions: format!("Does item {} directly bear on what the people are discussing right now, such that it would inform their next step?", c.label),
            criteria: Some((
                "Same subject, and it changes or informs what they are about to do.".into(),
                "Only shares a keyword, or is about a different subject.".into(),
            )),
        })
        .collect();
    q.push(yes_no("adds_new_info", "Would pointing the people at the relevant items tell them something not already said or linked in the conversation?"));
    q.push(yes_no(
        "seeking_help",
        "Is someone asking a question, stuck, or about to decide something?",
    ));
    q.push(yes_no(
        "social_only",
        "Is the conversation purely social, banter, or logistics unrelated to the team's work?",
    ));
    q.push(Question::Score {
        key: "welcome".into(),
        instructions:
            "How would the participants feel about a short note from the team assistant right now?"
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
    q.push(Question::Choice {
        key: "mode".into(),
        instructions: "What should the team assistant do now?".into(),
        options: [
            (
                "reply",
                "Post a short threaded note pointing at the relevant item.",
            ),
            (
                "react",
                "Add an emoji only, to signal there is a related item.",
            ),
            ("stay_silent", "Do nothing."),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .to_vec(),
    });
    q
}

/// What code concludes from the answers.
#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub should_engage: bool,
    pub engage_p: f64,
    /// The mode a channel that posts would use: `reply`, `react` or `stay_silent`.
    pub mode: &'static str,
    /// The candidate the post would cite.
    pub best: Option<String>,
}

fn yes(answers: &Answers, key: &str) -> f64 {
    match answers.get(key) {
        Some(Answer::YesNo(p)) => *p,
        _ => 0.0,
    }
}

/// Combines the answers (§5.3). Missing answers count as "no", so a short answer fails closed.
pub fn combine(answers: &Answers, candidates: &[Candidate], t: &Thresholds) -> Verdict {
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
    let welcome_ok = match answers.get("welcome") {
        Some(Answer::Score(p)) => p.iter().skip(2).take(2).sum::<f64>() >= WELCOME_MIN,
        _ => false,
    };
    let p = |m: &str| match answers.get("mode") {
        Some(Answer::Choice(probs)) => probs.get(m).copied().unwrap_or(0.0),
        _ => 0.0,
    };
    let signals_best = best.is_some_and(|(c, p)| p > 0.0 && c.source == Source::Signals);
    let mode = if p("reply") >= t.reply {
        "reply"
    } else if p("react") >= t.reply && !signals_best {
        // A Signals issue is only ever pointed at in words, never with an emoji alone.
        "react"
    } else {
        "stay_silent"
    };
    Verdict {
        should_engage: engage_p >= t.engage && welcome_ok && mode != "stay_silent",
        engage_p,
        mode,
        best: best.filter(|(_, p)| *p > 0.0).map(|(c, _)| c.id.clone()),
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
}
