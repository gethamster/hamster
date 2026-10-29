//! Goals, initiatives and measures are OKF concepts (ADR 0007). Agents author them as
//! files; this adapter keeps the read capabilities and returns exact revisions.
use super::ExecutionContext;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};

const KINDS: [&str; 3] = ["Goal", "Initiative", "Measure"];

pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "goals.list" => {
            crate::knowledge_files::execute_native(
                state,
                ctx,
                "knowledge.list",
                &json!({"types":KINDS,"standing":args.get("standing")}),
            )
            .await
        }
        "goals.get" => {
            let found =
                crate::knowledge_files::execute_native(state, ctx, "knowledge.get", &args).await?;
            let kind = found["document"]["type"].as_str().unwrap_or("");
            if !KINDS.iter().any(|k| k.eq_ignore_ascii_case(kind)) {
                return Err(AppError::NotFound);
            }
            Ok(found)
        }
        _ => Err(AppError::Invalid(
            "Goals are OKF files; author them through knowledge drafts and publication.".into(),
        )),
    }
}
