//! OpenAI Decisions (`gpt-6-luna`). Request and answer shapes verified against OpenAI's
//! Decisions guide (developers.openai.com/api/docs/guides/decisions, read 23 Nov 2026):
//! `model`, `input` and a named `questions` array of `predicate`, `choice` and `score`
//! items; `answers` come back as an array, one per name, and a question can be answered with
//! `type: "refusal"`. The page does not show the host or auth header: this adapter uses the
//! standard `https://api.openai.com/v1/decisions` and a Bearer key (the guide's `/v1/decisions`
//! path), and the first live call confirms them. The page shows no usage block, so input tokens
//! are not recorded. No EU host is set: the EU processing region is not selectable yet.
use super::{Auth, Decision, DecisionProvider, Kind, Request, Route};
use crate::chat::ambient::decide::{Answer, Answers, Question, Thresholds};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const MODEL: &str = "gpt-6-luna";
const ENDPOINT: &str = "https://api.openai.com/v1/decisions";
const MAX_QUESTIONS: usize = 400;
const MAX_LEVELS: usize = 10;

pub struct Openai {
    pub thresholds: Thresholds,
}

fn probability(value: &Value, what: &str) -> Result<f64, String> {
    super::wire::probability(value, what)
}

fn question(q: &Question) -> Result<Value, String> {
    Ok(match q {
        Question::YesNo {
            key,
            instructions,
            criteria,
        } => {
            // A predicate has no true/false descriptions, so they join the instructions.
            let text = match criteria {
                Some((t, f)) => format!("{instructions} True: {t} False: {f}"),
                None => instructions.clone(),
            };
            json!({"type": "predicate", "name": key, "instructions": text})
        }
        Question::Choice {
            key,
            instructions,
            options,
        } => {
            let choices: Vec<Value> = options
                .iter()
                .map(|(v, d)| {
                    if d.is_empty() {
                        json!({"value": v})
                    } else {
                        json!({"value": v, "description": d})
                    }
                })
                .collect();
            json!({"type": "choice", "name": key, "instructions": instructions, "choices": choices})
        }
        Question::Score {
            key,
            instructions,
            levels,
        } => {
            if !(2..=MAX_LEVELS).contains(&levels.len()) {
                return Err("schema: OpenAI scores take 2 to 10 levels".into());
            }
            let levels: Vec<Value> = levels
                .iter()
                .map(|l| json!({"label": l, "description": l}))
                .collect();
            json!({"type": "score", "name": key, "instructions": instructions, "levels": levels})
        }
    })
}

fn probability_of(entry: &Value, what: &str) -> Result<f64, String> {
    probability(&entry["probability"], what)
}

fn answer(q: &Question, a: &Value) -> Result<Answer, String> {
    let key = q.key();
    if a["type"] == "refusal" {
        return Err(format!("refusal: {key}"));
    }
    match q {
        Question::YesNo { .. } if a["type"] == "predicate" => {
            Ok(Answer::YesNo(probability_of(a, key)?))
        }
        Question::Choice { options, .. } if a["type"] == "choice" => {
            let entries = a["probabilities"]
                .as_array()
                .ok_or_else(|| format!("schema: {key} has no probabilities"))?;
            let mut out = BTreeMap::new();
            for e in entries {
                let value = e["value"]
                    .as_str()
                    .filter(|v| options.iter().any(|(id, _)| id == v));
                let value =
                    value.ok_or_else(|| format!("schema: {key} names an option not asked"))?;
                out.insert(value.to_owned(), probability_of(e, key)?);
            }
            if out.len() != options.len() {
                return Err(format!("schema: {key} lacks an option"));
            }
            Ok(Answer::Choice(out))
        }
        Question::Score { levels, .. } if a["type"] == "score" => {
            let entries = a["probabilities"]
                .as_array()
                .ok_or_else(|| format!("schema: {key} has no probabilities"))?;
            let mut out = vec![None; levels.len()];
            for e in entries {
                let i = e["value"]
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .filter(|i| *i < levels.len())
                    .ok_or_else(|| format!("schema: {key} has a level not asked"))?;
                out[i] = Some(probability_of(e, key)?);
            }
            let out: Option<Vec<f64>> = out.into_iter().collect();
            Ok(Answer::Score(
                out.ok_or_else(|| format!("schema: {key} lacks a level"))?,
            ))
        }
        _ => Err(format!("schema: {key} answered with the wrong type")),
    }
}

impl DecisionProvider for Openai {
    fn kind(&self) -> Kind {
        Kind::Openai
    }
    fn model(&self) -> &str {
        MODEL
    }
    fn thresholds(&self) -> Thresholds {
        self.thresholds
    }

    fn request(&self, state: &str, questions: &[Question]) -> Result<Request, String> {
        if questions.is_empty() || questions.len() > MAX_QUESTIONS {
            return Err("schema: OpenAI takes 1 to 400 questions".into());
        }
        let list = questions
            .iter()
            .map(question)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Request {
            route: Route::Direct {
                url: ENDPOINT.into(),
                auth: Auth::Bearer,
            },
            body: json!({"model": MODEL, "input": state, "questions": list}),
        })
    }

    fn parse(&self, body: &Value, questions: &[Question]) -> Result<Decision, String> {
        let list = body["answers"].as_array().ok_or("schema: no answers")?;
        let mut out = Answers::new();
        for q in questions {
            let a = list
                .iter()
                .find(|a| a["name"] == q.key())
                .ok_or_else(|| format!("schema: no answer for {}", q.key()))?;
            out.insert(q.key().to_owned(), answer(q, a)?);
        }
        Ok(Decision {
            answers: out,
            input_tokens: None,
            ..Decision::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openai() -> Openai {
        Openai {
            thresholds: Thresholds {
                engage: 0.7,
                reply: 0.8,
                addressee: 0.7,
            },
        }
    }

    fn asked() -> Vec<Question> {
        vec![
            Question::YesNo {
                key: "rel_k1".into(),
                instructions: "Relevant?".into(),
                criteria: Some(("same".into(), "other".into())),
            },
            Question::Score {
                key: "welcome".into(),
                instructions: "Welcome?".into(),
                levels: vec!["no".into(), "ok".into(), "yes".into()],
            },
            Question::Choice {
                key: "mode".into(),
                instructions: "Now?".into(),
                options: vec![
                    ("reply".into(), "say".into()),
                    ("stay_silent".into(), "".into()),
                ],
            },
        ]
    }

    fn response() -> Value {
        json!({"answers": [
            {"type": "predicate", "name": "rel_k1", "probability": 0.92},
            {"type": "choice", "name": "mode", "choice": "reply", "confidence": 0.9,
                "probabilities": [{"value": "stay_silent", "probability": 0.1}, {"value": "reply", "probability": 0.9}]},
            {"type": "score", "name": "welcome", "score": 1.1, "confidence": 0.55,
                "probabilities": [{"value": 0, "label": "no", "probability": 0.1},
                    {"value": 1, "label": "ok", "probability": 0.7}, {"value": 2, "label": "yes", "probability": 0.2}]}]})
    }

    #[test]
    fn builds_the_named_question_array() {
        let r = openai().request("chat", &asked()).unwrap();
        assert_eq!(
            r.route,
            Route::Direct {
                url: ENDPOINT.into(),
                auth: Auth::Bearer
            }
        );
        assert_eq!(r.body["model"], MODEL);
        assert_eq!(r.body["input"], "chat");
        let q = r.body["questions"].as_array().unwrap();
        assert_eq!(
            (q[0]["type"].as_str(), q[0]["name"].as_str()),
            (Some("predicate"), Some("rel_k1"))
        );
        assert_eq!(q[1]["levels"].as_array().unwrap().len(), 3);
        assert_eq!(q[1]["levels"][0]["label"], "no");
        assert_eq!(
            q[2]["choices"][0],
            json!({"value": "reply", "description": "say"})
        );
        assert_eq!(q[2]["choices"][1], json!({"value": "stay_silent"}));
    }

    #[test]
    fn reads_answers_in_any_order_by_name() {
        let d = openai().parse(&response(), &asked()).unwrap();
        assert_eq!(d.answers["rel_k1"], Answer::YesNo(0.92));
        assert_eq!(d.answers["welcome"], Answer::Score(vec![0.1, 0.7, 0.2]));
        let Answer::Choice(m) = &d.answers["mode"] else {
            panic!("choice")
        };
        assert_eq!(m["reply"], 0.9);
    }

    #[test]
    fn a_refusal_is_an_error_not_a_no() {
        let mut body = response();
        body["answers"][0] = json!({"type": "refusal", "name": "rel_k1"});
        let e = openai().parse(&body, &asked()).unwrap_err();
        assert!(e.starts_with("refusal"), "{e}");
    }

    #[test]
    fn missing_wrong_or_out_of_range_answers_are_errors() {
        let mut short = response();
        short["answers"].as_array_mut().unwrap().pop();
        assert!(openai().parse(&short, &asked()).is_err());
        let mut wrong = response();
        wrong["answers"][0]["type"] = json!("choice");
        assert!(openai().parse(&wrong, &asked()).is_err());
        let mut range = response();
        range["answers"][0]["probability"] = json!(-0.1);
        assert!(openai().parse(&range, &asked()).is_err());
        let mut level = response();
        level["answers"][2]["probabilities"][2]["value"] = json!(7);
        assert!(openai().parse(&level, &asked()).is_err());
    }

    #[test]
    fn refuses_more_than_400_questions_or_too_many_levels() {
        let many: Vec<Question> = (0..401)
            .map(|i| Question::YesNo {
                key: format!("q{i}"),
                instructions: "x".into(),
                criteria: None,
            })
            .collect();
        assert!(openai().request("s", &many).is_err());
        let wide = [Question::Score {
            key: "s".into(),
            instructions: "x".into(),
            levels: (0..11).map(|i| i.to_string()).collect(),
        }];
        assert!(openai().request("s", &wide).is_err());
    }
}
