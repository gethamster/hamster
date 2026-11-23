//! Microsoft-Decision-1.1 on Azure AI Foundry. UNVERIFIED, and disabled unless an operator names
//! `azure_foundry` in `STUDIO_DECISION_UNVERIFIED_PROVIDERS`.
//!
//! What is known (Microsoft Tech Community post, read 23 Nov 2026): `POST
//! {resource root}/providers/microsoft/v1/systemone` with `model` (the deployment name),
//! `state` and keyed `questions` of type `noul` and `choice`; `answers` keyed by question.
//! What is NOT known, and so is assumed here:
//! - The post shows no response sample. The `noul` and `choice` answer fields (`noul`,
//!   `probabilities` keyed by option) are read from its client code, not from a schema.
//! - A `score` question is not documented. This adapter never sends one: it asks the levels as a
//!   `choice` with ids `level_0`, `level_1`… and reads the probabilities back by index.
//! - Yes/no criteria are not documented, so none are sent; the question text carries the meaning.
//! - Auth is a Microsoft Entra bearer token (scope `https://cognitiveservices.azure.com/.default`),
//!   not an API key. This adapter sends whatever bearer token the admin stored; it does not
//!   obtain or refresh one, and Entra tokens expire in about an hour. A real integration needs a
//!   client-credential flow.
//! - Usage is not shown, so input tokens are not recorded.
use super::{Auth, Decision, DecisionProvider, Kind, Request, Route, wire};
use crate::chat::ambient::decide::{Answer, Question, Thresholds};
use serde_json::{Value, json};

pub const PATH: &str = "/providers/microsoft/v1/systemone";

pub struct Foundry {
    /// The deployment name.
    pub model: String,
    /// `https://<resource host>`, validated by `endpoint_origin`.
    pub origin: String,
    pub thresholds: Thresholds,
}

fn level_id(i: usize) -> String {
    format!("level_{i}")
}

/// The questions as asked: a score becomes a choice over its levels.
fn lowered(questions: &[Question]) -> Vec<Question> {
    questions
        .iter()
        .map(|q| match q {
            Question::Score {
                key,
                instructions,
                levels,
            } => Question::Choice {
                key: key.clone(),
                instructions: instructions.clone(),
                options: levels
                    .iter()
                    .enumerate()
                    .map(|(i, l)| (level_id(i), l.clone()))
                    .collect(),
            },
            other => other.clone(),
        })
        .collect()
}

/// A Foundry resource root: `https://host`, no credentials, path, query or fragment, no IP
/// literal and no internal host name. Returns it without a trailing slash.
pub fn endpoint_origin(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| "The endpoint is not a valid address.")?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let internal = ["localhost", ".local", ".internal", ".svc", ".cluster.local"]
        .iter()
        .any(|s| host == s.trim_start_matches('.') || host.ends_with(s));
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || (url.path() != "/" && !url.path().is_empty())
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.host(), Some(url::Host::Domain(_)))
        || !host.contains('.')
        || internal
    {
        return Err("The endpoint must be an https resource root such as https://name.services.ai.azure.com.".into());
    }
    Ok(format!("https://{host}"))
}

impl DecisionProvider for Foundry {
    fn kind(&self) -> Kind {
        Kind::AzureFoundry
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn thresholds(&self) -> Thresholds {
        self.thresholds
    }

    fn request(&self, state: &str, questions: &[Question]) -> Result<Request, String> {
        Ok(Request {
            route: Route::Direct {
                url: format!("{}{PATH}", self.origin),
                auth: Auth::Bearer,
            },
            body: json!({
                "model": self.model,
                "state": state,
                "questions": wire::keyed_questions(&lowered(questions), None),
            }),
        })
    }

    fn parse(&self, body: &Value, questions: &[Question]) -> Result<Decision, String> {
        let mut answers = wire::parse_keyed(&body["answers"], &lowered(questions))?;
        for q in questions {
            if let Question::Score { key, levels, .. } = q
                && let Some(Answer::Choice(p)) = answers.remove(key)
            {
                let by_level = (0..levels.len()).map(|i| p[&level_id(i)]).collect();
                answers.insert(key.clone(), Answer::Score(by_level));
            }
        }
        Ok(Decision {
            answers,
            input_tokens: None,
            ..Decision::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn foundry() -> Foundry {
        Foundry {
            model: "my-decision".into(),
            origin: "https://res.services.ai.azure.com".into(),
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
                criteria: Some(("a".into(), "b".into())),
            },
            Question::Score {
                key: "welcome".into(),
                instructions: "Welcome?".into(),
                levels: vec!["no".into(), "yes".into()],
            },
        ]
    }

    #[test]
    fn never_sends_a_score_or_yes_no_criteria() {
        let r = foundry().request("chat", &asked()).unwrap();
        assert_eq!(
            r.route,
            Route::Direct {
                url: "https://res.services.ai.azure.com/providers/microsoft/v1/systemone".into(),
                auth: Auth::Bearer
            }
        );
        assert_eq!(r.body["model"], "my-decision");
        let q = &r.body["questions"];
        assert!(q["rel_k1"]["criteria"].is_null());
        assert_eq!(q["welcome"]["type"], "choice");
        assert_eq!(q["welcome"]["criteria"]["level_1"], "yes");
        assert!(!r.body.to_string().contains("\"score\""));
    }

    #[test]
    fn reads_a_lowered_score_back_by_index() {
        let body = json!({"answers": {
            "rel_k1": {"noul": 0.4},
            "welcome": {"choice": "level_1", "probabilities": {"level_0": 0.25, "level_1": 0.75}}}});
        let d = foundry().parse(&body, &asked()).unwrap();
        assert_eq!(d.answers["welcome"], Answer::Score(vec![0.25, 0.75]));
        assert_eq!(d.answers["rel_k1"], Answer::YesNo(0.4));
        assert!(foundry().parse(&json!({"answers": {}}), &asked()).is_err());
    }

    #[test]
    fn the_endpoint_must_be_a_public_https_resource_root() {
        assert_eq!(
            endpoint_origin("https://Res.Services.AI.azure.com/").unwrap(),
            "https://res.services.ai.azure.com"
        );
        for bad in [
            "http://res.azure.com",
            "https://127.0.0.1",
            "https://[::1]",
            "https://localhost",
            "https://metadata.internal",
            "https://svc.default.svc",
            "https://res.azure.com/path",
            "https://res.azure.com?x=1",
            "https://u:p@res.azure.com",
            "https://res.azure.com:8443",
            "https://intranet",
            "not a url",
        ] {
            assert!(endpoint_origin(bad).is_err(), "{bad}");
        }
    }
}
