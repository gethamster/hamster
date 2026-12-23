//! Which model built-in coding runs on: the instance's Default, else the installation's model,
//! read from Studio when a session starts or is steered. It is never the model somebody chose
//! for Chief.
//!
//! This says only which model. `native_coding` runs the coding loop on it.
use crate::client::StudioClient;
use crate::native_coding::Route;
use anyhow::Context;
use serde_json::{Value, json};

/// The work the model is for. A Studio that knows it repeats it in its answer.
const JOB: &str = "coding";

/// The model as the session is told it: `provider`, `modelId` and what Studio says about it.
/// `chosen` marks one Studio named, which the session then uses instead of the model its
/// environment was packaged with. `refusal` alone is why no session can run.
pub(crate) async fn read(client: &StudioClient, route: Route) -> anyhow::Result<Value> {
    let packaged = packaged()?;
    let answer = client
        .execute(
            "model.selection",
            json!({"role":"delivery","job":JOB,"model":packaged.clone(),
                "webSearchCapable":true,"endpointCapable":true,"smallContextCapable":true}),
        )
        .await
        .context("The model for built-in coding could not be read")?;
    Ok(from_answer(&answer, packaged, route))
}

/// The model this agent was packaged with.
pub(crate) fn packaged() -> anyhow::Result<Value> {
    let packaged = crate::execution::ExecutionConfig::from_env()?;
    Ok(json!({"provider": packaged.provider.name(), "modelId": packaged.model_id}))
}

fn from_answer(answer: &Value, packaged: Value, route: Route) -> Value {
    if let Some(refusal) = answer["refusal"].as_str() {
        return json!({ "refusal": refusal });
    }
    let selection = &answer["selection"];
    let knows_job = answer["job"] == JOB;
    // A Studio from before the job answers for the thread. Its broker takes only the packaged
    // model for coding; without a broker the thread's model is the one with a key here.
    let named = selection.is_object() && (knows_job || route == Route::Direct);
    let mut model = if named { selection.clone() } else { packaged };
    model["webSearch"] = json!(answer["webSearch"] == true);
    if named && knows_job {
        model["chosen"] = json!(true);
    }
    model
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packaged_model() -> Value {
        json!({"provider":"vertex","modelId":"gemini-4-hydrogen"})
    }

    fn selection() -> Value {
        json!({"provider":"openrouter","modelId":"particle-ai/particle-1","contextWindowTokens":1_048_576})
    }

    #[test]
    fn the_teams_model_is_used_on_every_route() {
        let answer = json!({"job":"coding","selection":selection(),"webSearch":true});
        for route in [Route::Relay, Route::Gateway, Route::Direct] {
            let model = from_answer(&answer, packaged_model(), route);
            assert_eq!(model["modelId"], "particle-ai/particle-1", "{route:?}");
            assert_eq!(model["chosen"], true, "{route:?}");
            assert_eq!(model["webSearch"], true, "{route:?}");
        }
    }

    #[test]
    fn with_nothing_chosen_the_installations_model_is_used() {
        let answer = json!({"job":"coding","selection":null});
        let model = from_answer(&answer, packaged_model(), Route::Relay);
        assert_eq!(model["modelId"], "gemini-4-hydrogen");
        assert!(model.get("chosen").is_none());
    }

    #[test]
    fn a_refusal_names_no_model_to_fall_back_to() {
        let answer = json!({"job":"coding","refusal":"The connection is gone."});
        assert_eq!(
            from_answer(&answer, packaged_model(), Route::Relay),
            json!({"refusal":"The connection is gone."})
        );
    }

    /// An older Studio answers with the thread's model, which is Chief's. A brokered session
    /// keeps the packaged model it had with that Studio; elsewhere only that model has a key.
    #[test]
    fn an_older_studio_keeps_what_it_did() {
        let answer = json!({"selection":selection(),"webSearch":false});
        for route in [Route::Relay, Route::Gateway] {
            let model = from_answer(&answer, packaged_model(), route);
            assert_eq!(model["modelId"], "gemini-4-hydrogen", "{route:?}");
            assert!(model.get("chosen").is_none());
        }
        let direct = from_answer(&answer, packaged_model(), Route::Direct);
        assert_eq!(direct["modelId"], "particle-ai/particle-1");
        assert!(direct.get("chosen").is_none());
    }
}
