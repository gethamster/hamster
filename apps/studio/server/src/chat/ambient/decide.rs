//! The Tier 2 decision: the questions sent to the decision model, reading its answers, and
//! combining them in code (features/slack-and-teams-team-bots.md §5.2–5.3). Pure, so the rules
//! are tested without a model.
use serde_json::{Value, json};

/// Engage and public-reply thresholds for Jev 1.14 (D10). Re-tuned per provider and version.
pub const T_ENGAGE: f64 = 0.75;
pub const T_REPLY: f64 = 0.80;
/// `welcome` must put at least this much probability on "somewhat helpful" or better.
const WELCOME_MIN: f64 = 0.6;

/// One retrieved item the people might be pointed at.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// `K1`, `K2`… as the model sees it.
    pub label: String,
    pub id: String,
    pub title: String,
    pub kind: String,
    pub standing: String,
    pub snippet: String,
    pub score: f64,
}

/// The shared state: the conversation and the candidate items, as text the model reads.
pub fn state(conversation: &str, candidates: &[Candidate]) -> String {
    let items: Vec<String> = candidates
        .iter()
        .map(|c| {
            format!(
                "[{}] {} {} ({}): {}. Excerpt: {}",
                c.label, c.standing, c.kind, c.id, c.title, c.snippet
            )
        })
        .collect();
    format!(
        "Conversation in a team chat channel (oldest first; the last lines are new):\n{conversation}\n\nItems from the team's knowledge:\n{}",
        items.join("\n")
    )
}

/// One batched request's questions, keyed as in the feature note. Each answers independently.
pub fn questions(candidates: &[Candidate]) -> Value {
    let mut q = serde_json::Map::new();
    for c in candidates {
        q.insert(
            format!("rel_{}", c.label.to_lowercase()),
            json!({"type":"noul",
                "instructions": format!("Does knowledge document {} directly bear on what the people are discussing right now, such that it would inform their next step?", c.label),
                "criteria": {"true":"Same subject, and it changes or informs what they are about to do.","false":"Only shares a keyword, or is about a different subject."}}),
        );
    }
    let yes_no = |instructions: &str| json!({"type":"noul","instructions":instructions});
    q.insert("adds_new_info".into(), yes_no("Would pointing the people at the relevant items tell them something not already said or linked in the conversation?"));
    q.insert(
        "seeking_help".into(),
        yes_no("Is someone asking a question, stuck, or about to decide something?"),
    );
    q.insert(
        "social_only".into(),
        yes_no(
            "Is the conversation purely social, banter, or logistics unrelated to the team's work?",
        ),
    );
    q.insert("welcome".into(), json!({"type":"score",
        "instructions":"How would the participants feel about a short note from the team assistant right now?",
        "criteria":["Annoyed or interrupted","Indifferent","Somewhat helpful","Clearly grateful"]}));
    q.insert(
        "mode".into(),
        json!({"type":"choice",
        "instructions":"What should the team assistant do now?",
        "criteria":{"reply":"Post a short threaded note pointing at the relevant item.",
            "react":"Add an emoji only, to signal there is a related item.",
            "stay_silent":"Do nothing."}}),
    );
    Value::Object(q)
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

fn yes(answers: &Value, key: &str) -> f64 {
    answers[key]["noul"].as_f64().unwrap_or(0.0)
}

/// Combines the answers (§5.3). Missing answers count as "no", so a short answer fails closed.
pub fn combine(answers: &Value, candidates: &[Candidate]) -> Verdict {
    let best = candidates
        .iter()
        .map(|c| (c, yes(answers, &format!("rel_{}", c.label.to_lowercase()))))
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let best_rel = best.map_or(0.0, |(_, p)| p);
    let engage_p = best_rel * yes(answers, "adds_new_info") * (1.0 - yes(answers, "social_only"));
    let welcome = &answers["welcome"]["probabilities"];
    let welcome_ok = ["2", "3"]
        .iter()
        .filter_map(|k| welcome[*k].as_f64())
        .sum::<f64>()
        >= WELCOME_MIN;
    let probs = &answers["mode"]["probabilities"];
    let p = |m: &str| probs[m].as_f64().unwrap_or(0.0);
    let mode = if p("reply") >= T_REPLY {
        "reply"
    } else if p("react") >= T_REPLY {
        "react"
    } else {
        "stay_silent"
    };
    Verdict {
        should_engage: engage_p >= T_ENGAGE && welcome_ok && mode != "stay_silent",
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
            label: label.into(),
            id: format!("doc-{label}"),
            title: "One flow".into(),
            kind: "decision".into(),
            standing: "accepted".into(),
            snippet: "chat_events with a provider value".into(),
            score: 9.0,
        }
    }

    fn answers(rel: f64, new: f64, social: f64, welcome: [f64; 4], reply: f64) -> Value {
        json!({
            "rel_k1": {"noul": 0.1}, "rel_k2": {"noul": rel},
            "adds_new_info": {"noul": new}, "social_only": {"noul": social},
            "welcome": {"probabilities": {"0": welcome[0], "1": welcome[1], "2": welcome[2], "3": welcome[3]}},
            "mode": {"probabilities": {"reply": reply, "react": 0.0, "stay_silent": 1.0 - reply}},
        })
    }

    #[test]
    fn engages_only_when_relevant_new_welcome_and_reply_all_clear() {
        let c = [candidate("K1"), candidate("K2")];
        let yes = combine(&answers(0.95, 0.9, 0.05, [0.05, 0.1, 0.45, 0.4], 0.85), &c);
        assert!(yes.should_engage && yes.mode == "reply");
        assert_eq!(yes.best.as_deref(), Some("doc-K2"));
        // Each gate alone keeps it silent.
        assert!(!combine(&answers(0.5, 0.9, 0.05, [0.0, 0.1, 0.5, 0.4], 0.9), &c).should_engage);
        assert!(!combine(&answers(0.95, 0.9, 0.6, [0.0, 0.1, 0.5, 0.4], 0.9), &c).should_engage);
        assert!(!combine(&answers(0.95, 0.9, 0.05, [0.3, 0.3, 0.2, 0.2], 0.9), &c).should_engage);
        let quiet = combine(&answers(0.95, 0.9, 0.05, [0.0, 0.1, 0.5, 0.4], 0.7), &c);
        assert!(!quiet.should_engage && quiet.mode == "stay_silent");
    }

    #[test]
    fn missing_answers_fail_closed() {
        let v = combine(&json!({}), &[candidate("K1")]);
        assert!(!v.should_engage && v.mode == "stay_silent" && v.best.is_none());
    }

    #[test]
    fn asks_one_relevance_question_per_candidate() {
        let q = questions(&[candidate("K1"), candidate("K2")]);
        assert!(q["rel_k1"]["type"] == "noul" && q["rel_k2"].is_object());
        assert_eq!(q["welcome"]["criteria"].as_array().unwrap().len(), 4);
        assert!(q["mode"]["criteria"]["stay_silent"].is_string());
    }
}
