//! Jev (TypeSafe), the default decision model. With `STUDIO_TYPESAFE_API_KEY` set (`cargo dev`,
//! a self-hosted operator's own key) or an organization's own TypeSafe key, Studio calls TypeSafe
//! directly; with an organization's own OpenRouter key, it calls OpenRouter's TypeSafe-compatible
//! route. Without either, hosted Studio (`STUDIO_VERTEX_TRANSPORT=broker`) calls through the
//! shared model broker, which holds the one platform key, picks the upstream (OpenRouter by
//! default) and bills the instance (`/sessions/typesafe`). Verified against TypeSafe's published
//! API (feature note §1.1): `POST /v1/systemone` with `state`, `model` and keyed `questions`;
//! OpenRouter serves the same shape at `/api/v1/systemone` and adds `usage.cost`.
use super::{Auth, Decision, DecisionProvider, Kind, Request, Route, wire};
use crate::chat::ambient::decide::{Question, Thresholds};
use serde_json::{Value, json};

pub const MODEL: &str = "jev-1.14.0";
/// The same model as OpenRouter names it.
pub const OPENROUTER_MODEL: &str = "typesafe/jev-1.14";
const ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/systemone";
const BROKER_PATH: &str = "/sessions/typesafe";

/// Starting settings for Jev 1.14 (D10, E5). Other versions start here too until re-tuned.
pub const DEFAULT_THRESHOLDS: Thresholds = Thresholds {
    engage: 0.75,
    reply: 0.80,
    addressee: 0.70,
};

/// `jev-<major>.<minor>.<patch>`: a pinned version. `jev-latest` and `jev-preview` move, and
/// thresholds belong to a version, so they are refused.
pub fn pinned_version(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("jev-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `typesafe/jev-<major>.<minor>`: a pinned version as OpenRouter names it. The moving alias
/// `~typesafe/jev-latest` is refused.
pub fn pinned_openrouter(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("typesafe/jev-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Where a Jev request goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// TypeSafe, with the caller's TypeSafe key.
    Typesafe,
    /// OpenRouter, with the caller's OpenRouter key: zero data retention and no fallback.
    Openrouter,
    /// The model broker, which holds the platform key and bills the instance.
    Broker,
}

pub struct Jev {
    pub model: String,
    pub thresholds: Thresholds,
    pub via: Via,
}

impl DecisionProvider for Jev {
    fn kind(&self) -> Kind {
        if self.via == Via::Openrouter {
            Kind::Openrouter
        } else {
            Kind::Typesafe
        }
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn thresholds(&self) -> Thresholds {
        self.thresholds
    }

    fn request(&self, state: &str, questions: &[Question]) -> Result<Request, String> {
        let route = match self.via {
            Via::Broker => Route::Broker { path: BROKER_PATH },
            Via::Typesafe => Route::Direct {
                url: ENDPOINT.into(),
                auth: Auth::Bearer,
            },
            Via::Openrouter => Route::Direct {
                url: OPENROUTER_ENDPOINT.into(),
                auth: Auth::Bearer,
            },
        };
        let mut body = json!({
            "model": self.model,
            "state": state,
            "questions": wire::keyed_questions(questions, Some(("true", "false"))),
        });
        if self.via == Via::Openrouter {
            // A router-side fallback could name a language model (§12.1).
            body["provider"] = json!({"zdr": true, "allow_fallbacks": false});
        }
        Ok(Request { route, body })
    }

    fn parse(&self, body: &Value, questions: &[Question]) -> Result<Decision, String> {
        Ok(Decision {
            answers: wire::parse_keyed(&body["answers"], questions)?,
            input_tokens: body["usage"]["input_tokens"].as_i64(),
            cost_usd: body["usage"]["cost"]
                .as_f64()
                .filter(|c| c.is_finite() && *c >= 0.0),
            ..Decision::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ambient::decide::{Answer, questions};

    fn jev(via: Via) -> Jev {
        Jev {
            model: MODEL.into(),
            thresholds: DEFAULT_THRESHOLDS,
            via,
        }
    }

    fn asked() -> Vec<Question> {
        let c = crate::chat::ambient::decide::Candidate {
            source: crate::chat::ambient::decide::Source::Knowledge,
            label: "K1".into(),
            id: "d".into(),
            title: "t".into(),
            kind: "decision".into(),
            standing: "accepted".into(),
            snippet: "s".into(),
            score: 1.0,
        };
        questions(&[c])
    }

    /// Feature note §5.6, trimmed to the questions asked here.
    fn response() -> Value {
        json!({"model": MODEL, "answers": {
            "rel_k1": {"type": "noul", "noul": 0.93},
            "adds_new_info": {"type": "noul", "noul": 0.88},
            "seeking_help": {"type": "noul", "noul": 0.5},
            "social_only": {"type": "noul", "noul": 0.04},
            "welcome": {"type": "score", "score": 2.31,
                "legend": {"0": "a", "1": "b", "2": "c", "3": "d"},
                "probabilities": {"0": 0.03, "1": 0.09, "2": 0.42, "3": 0.46}, "confidence": 0.41},
            "mode": {"type": "choice", "choice": "reply", "confidence": 0.71,
                "probabilities": {"react": 0.12, "reply": 0.84, "stay_silent": 0.04}}},
            "usage": {"input_tokens": 1460, "output_tokens": 52}})
    }

    #[test]
    fn builds_the_native_request() {
        let r = jev(Via::Typesafe).request("state text", &asked()).unwrap();
        assert_eq!(
            r.route,
            Route::Direct {
                url: ENDPOINT.into(),
                auth: Auth::Bearer
            }
        );
        assert_eq!(r.body["model"], MODEL);
        assert_eq!(r.body["state"], "state text");
        let q = &r.body["questions"];
        assert_eq!(q["rel_k1"]["type"], "noul");
        assert!(q["rel_k1"]["criteria"]["true"].is_string());
        assert!(q["adds_new_info"]["criteria"].is_null());
        assert_eq!(q["welcome"]["criteria"].as_array().unwrap().len(), 4);
        assert!(q["mode"]["criteria"]["stay_silent"].is_string());
        assert!(r.body["provider"].is_null());
        assert_eq!(
            jev(Via::Broker).request("s", &asked()).unwrap().route,
            Route::Broker { path: BROKER_PATH }
        );
        let mut routed = jev(Via::Openrouter);
        routed.model = OPENROUTER_MODEL.into();
        let r = routed.request("s", &asked()).unwrap();
        assert_eq!(
            r.route,
            Route::Direct {
                url: OPENROUTER_ENDPOINT.into(),
                auth: Auth::Bearer
            }
        );
        assert_eq!(r.body["model"], OPENROUTER_MODEL);
        assert_eq!(
            r.body["provider"],
            json!({"zdr": true, "allow_fallbacks": false})
        );
        assert_eq!(routed.kind(), Kind::Openrouter);
    }

    #[test]
    fn reads_the_documented_answers() {
        let d = jev(Via::Typesafe).parse(&response(), &asked()).unwrap();
        assert_eq!(d.input_tokens, Some(1460));
        assert_eq!(d.cost_usd, None, "TypeSafe reports no cost");
        let mut priced = response();
        priced["usage"]["cost"] = json!(0.0000613);
        assert_eq!(
            jev(Via::Broker).parse(&priced, &asked()).unwrap().cost_usd,
            Some(0.0000613)
        );
        assert_eq!(d.answers["rel_k1"], Answer::YesNo(0.93));
        let Answer::Score(w) = &d.answers["welcome"] else {
            panic!("score")
        };
        assert_eq!(w, &[0.03, 0.09, 0.42, 0.46]);
    }

    #[test]
    fn a_missing_or_bad_answer_is_an_error_not_a_zero() {
        let mut missing = response();
        missing["answers"].as_object_mut().unwrap().remove("mode");
        assert!(jev(Via::Typesafe).parse(&missing, &asked()).is_err());
        let mut bad = response();
        bad["answers"]["rel_k1"]["noul"] = json!(1.5);
        assert!(jev(Via::Typesafe).parse(&bad, &asked()).is_err());
        assert!(jev(Via::Typesafe).parse(&json!({}), &asked()).is_err());
    }

    #[test]
    fn only_pinned_versions_are_accepted() {
        assert!(pinned_version("jev-1.14.0") && pinned_version("jev-1.13.0"));
        for m in [
            "jev-latest",
            "jev-preview",
            "jev-1.14",
            "jev",
            "gpt-6-luna",
            "",
        ] {
            assert!(!pinned_version(m), "{m}");
        }
        assert!(pinned_openrouter(OPENROUTER_MODEL));
        for m in [
            "~typesafe/jev-latest",
            "typesafe/jev-1.14.0",
            "typesafe/jev-router",
            "jev-1.14.0",
            "typesafe/jev-1",
        ] {
            assert!(!pinned_openrouter(m), "{m}");
        }
    }
}
