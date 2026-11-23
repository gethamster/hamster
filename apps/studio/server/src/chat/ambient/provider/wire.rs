//! Parts the adapters share. Jev, Gemini Decision 1 and Microsoft-Decision-1.1 all key
//! questions and answers by our own key (`answers: {key: {noul | probabilities}}`); OpenAI names
//! them in arrays and has its own reader.
use crate::chat::ambient::decide::{Answer, Answers, Question};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// A probability: finite and in 0..=1. Anything else is a schema error, never a zero.
pub fn probability(value: &Value, what: &str) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
        .ok_or_else(|| format!("schema: {what} is not a probability"))
}

/// `{key: {type, instructions, criteria?}}` with the criteria shape the provider documents.
/// `noul_criteria` names the true and false fields; `None` leaves yes/no criteria out.
pub fn keyed_questions(
    questions: &[Question],
    noul_criteria: Option<(&str, &str)>,
) -> Map<String, Value> {
    let mut map = Map::new();
    for q in questions {
        let (key, body) = match q {
            Question::YesNo {
                key,
                instructions,
                criteria,
            } => {
                let mut body = json!({"type": "noul", "instructions": instructions});
                if let (Some((t, f)), Some((tv, fv))) = (noul_criteria, criteria) {
                    body["criteria"] = json!({ t: tv, f: fv });
                }
                (key, body)
            }
            Question::Choice {
                key,
                instructions,
                options,
            } => {
                let criteria: Map<String, Value> =
                    options.iter().map(|(k, d)| (k.clone(), json!(d))).collect();
                (
                    key,
                    json!({"type": "choice", "instructions": instructions, "criteria": criteria}),
                )
            }
            Question::Score {
                key,
                instructions,
                levels,
            } => (
                key,
                json!({"type": "score", "instructions": instructions, "criteria": levels}),
            ),
        };
        map.insert(key.clone(), body);
    }
    map
}

/// Reads a keyed `answers` object against the questions asked. Every asked key must be there.
pub fn parse_keyed(answers: &Value, questions: &[Question]) -> Result<Answers, String> {
    let map = answers.as_object().ok_or("schema: no answers")?;
    let mut out = Answers::new();
    for q in questions {
        let a = map
            .get(q.key())
            .filter(|a| a.is_object())
            .ok_or_else(|| format!("schema: no answer for {}", q.key()))?;
        out.insert(q.key().to_owned(), keyed_answer(q, a)?);
    }
    Ok(out)
}

fn keyed_answer(q: &Question, a: &Value) -> Result<Answer, String> {
    let key = q.key();
    match q {
        Question::YesNo { .. } => Ok(Answer::YesNo(probability(&a["noul"], key)?)),
        Question::Choice { options, .. } => {
            let probs = a["probabilities"]
                .as_object()
                .ok_or_else(|| format!("schema: {key} has no probabilities"))?;
            let mut out = BTreeMap::new();
            for (id, _) in options {
                let p = probability(&probs[id], &format!("{key}.{id}"))?;
                out.insert(id.clone(), p);
            }
            if probs.keys().any(|k| !options.iter().any(|(id, _)| id == k)) {
                return Err(format!("schema: {key} names an option not asked"));
            }
            Ok(Answer::Choice(out))
        }
        Question::Score { levels, .. } => {
            let probs = a["probabilities"]
                .as_object()
                .ok_or_else(|| format!("schema: {key} has no probabilities"))?;
            let out = (0..levels.len())
                .map(|i| probability(&probs[&i.to_string()], &format!("{key}.{i}")))
                .collect::<Result<Vec<_>, _>>()?;
            if probs.len() != levels.len() {
                return Err(format!("schema: {key} has the wrong number of levels"));
            }
            Ok(Answer::Score(out))
        }
    }
}
