//! Conservative admission for resuming a native dispatch before its model input fence.
use serde_json::Value;

pub(super) fn safe_stage(
    reference: &Value,
    observed_session: Option<&str>,
    input_observed: bool,
) -> bool {
    if input_observed
        || reference["dispatchAccepted"].as_bool() == Some(true)
        || reference["dispatchStarted"].as_bool() == Some(true)
    {
        return false;
    }
    match reference["sessionId"].as_str() {
        // Every input send binds first. A missing binding can only have created an empty session.
        None => true,
        Some(bound) => observed_session == Some(bound) && reference["dispatchStage"] == "prewarmed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_unstarted_native_stage_can_resume() {
        assert!(safe_stage(&json!({}), None, false));
        assert!(safe_stage(&json!({}), Some("original"), false));
        let bound = json!({"sessionId":"original","dispatchStage":"prewarmed"});
        assert!(safe_stage(&bound, Some("original"), false));
        assert!(!safe_stage(&bound, None, false));
        assert!(!safe_stage(&bound, Some("replacement"), false));
        assert!(!safe_stage(&bound, Some("original"), true));
        assert!(!safe_stage(
            &json!({"sessionId":"original"}),
            Some("original"),
            false
        ));
        for field in ["dispatchStarted", "dispatchAccepted"] {
            let fenced = json!({"sessionId":"original","dispatchStage":"prewarmed",field:true});
            assert!(!safe_stage(&fenced, Some("original"), false));
        }
    }
}
