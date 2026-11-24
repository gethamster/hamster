//! Gemini Decision 1 on the Gemini API (`gemini-decision-1`). Verified against Google's
//! published Decisions API page (aistudio.google.com/docs/decisions-api, read 23 Nov 2026):
//! `POST https://generativelanguage.googleapis.com/v1beta/decisions`, key in `x-goog-api-key`,
//! `model` + `input` + keyed `questions`; answers keyed the same way. The Gemini API has no EU
//! data residency (§1.2). Not on Vertex yet; that adapter waits for Google (D9).
use super::{Auth, Decision, DecisionProvider, Kind, Request, Route, wire};
use crate::chat::ambient::decide::{Question, Thresholds};
use serde_json::{Value, json};

pub const MODEL: &str = "gemini-decision-1";
const ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";

pub struct Gemini {
    pub thresholds: Thresholds,
}

impl DecisionProvider for Gemini {
    fn kind(&self) -> Kind {
        Kind::Gemini
    }
    fn model(&self) -> &str {
        MODEL
    }
    fn thresholds(&self) -> Thresholds {
        self.thresholds
    }

    fn request(&self, state: &str, questions: &[Question]) -> Result<Request, String> {
        if questions.is_empty() || questions.len() > 1000 {
            return Err("schema: Gemini takes 1 to 1000 questions".into());
        }
        // Keys must match [A-Za-z0-9_-]+ and be at most 64 characters.
        if questions.iter().any(|q| {
            let k = q.key();
            k.is_empty()
                || k.len() > 64
                || !k
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }) {
            return Err("schema: a question key is not valid for Gemini".into());
        }
        Ok(Request {
            route: Route::Direct {
                url: ENDPOINT.into(),
                auth: Auth::Header("x-goog-api-key"),
            },
            body: json!({
                "model": MODEL,
                "input": state,
                "questions": wire::keyed_questions(questions, Some(("true_description", "false_description"))),
            }),
        })
    }

    fn parse(&self, body: &Value, questions: &[Question]) -> Result<Decision, String> {
        Ok(Decision {
            answers: wire::parse_keyed(&body["answers"], questions)?,
            input_tokens: body["usage"]["total_input_tokens"].as_i64(),
            ..Decision::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ambient::decide::Answer;

    fn gemini() -> Gemini {
        Gemini {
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
                instructions: "Is it relevant?".into(),
                criteria: Some(("Same subject".into(), "Other subject".into())),
            },
            Question::Score {
                key: "welcome".into(),
                instructions: "How welcome?".into(),
                levels: vec!["no".into(), "ok".into(), "yes".into()],
            },
            Question::Choice {
                key: "mode".into(),
                instructions: "What now?".into(),
                options: vec![
                    ("reply".into(), "say".into()),
                    ("stay_silent".into(), "".into()),
                ],
            },
        ]
    }

    #[test]
    fn builds_the_documented_request() {
        let r = gemini().request("the chat", &asked()).unwrap();
        assert_eq!(
            r.route,
            Route::Direct {
                url: ENDPOINT.into(),
                auth: Auth::Header("x-goog-api-key")
            }
        );
        assert_eq!(r.body["model"], MODEL);
        assert_eq!(r.body["input"], "the chat");
        let q = &r.body["questions"];
        assert_eq!(q["rel_k1"]["criteria"]["true_description"], "Same subject");
        assert_eq!(
            q["rel_k1"]["criteria"]["false_description"],
            "Other subject"
        );
        assert_eq!(q["welcome"]["criteria"].as_array().unwrap().len(), 3);
        // An empty option description is allowed.
        assert_eq!(q["mode"]["criteria"]["stay_silent"], "");
    }

    #[test]
    fn refuses_a_key_the_api_would_reject() {
        let q = [Question::YesNo {
            key: "bad key".into(),
            instructions: "x".into(),
            criteria: None,
        }];
        assert!(gemini().request("s", &q).is_err());
    }

    #[test]
    fn reads_the_documented_answers() {
        let body = json!({"answers": {
            "rel_k1": {"type": "noul", "noul": 0.99, "confidence": 0.99},
            "welcome": {"type": "score", "score": 1.12,
                "legend": {"0": "no", "1": "ok", "2": "yes"},
                "probabilities": {"0": 0.03, "1": 0.83, "2": 0.14}, "confidence": 0.83},
            "mode": {"type": "choice", "choice": "reply",
                "probabilities": {"reply": 0.9, "stay_silent": 0.1}, "confidence": 0.9}},
            "usage": {"total_input_tokens": 100, "total_output_tokens": 0, "total_tokens": 100}});
        let d = gemini().parse(&body, &asked()).unwrap();
        assert_eq!(d.input_tokens, Some(100));
        assert_eq!(d.answers["rel_k1"], Answer::YesNo(0.99));
        assert_eq!(d.answers["welcome"], Answer::Score(vec![0.03, 0.83, 0.14]));
    }

    #[test]
    fn a_safety_block_or_short_answer_is_an_error() {
        let blocked = json!({"error": {"code": 400, "message": "blocked"}});
        assert!(gemini().parse(&blocked, &asked()).is_err());
        let short = json!({"answers": {"rel_k1": {"type": "noul", "noul": 0.5}}});
        assert!(gemini().parse(&short, &asked()).is_err());
    }
}
