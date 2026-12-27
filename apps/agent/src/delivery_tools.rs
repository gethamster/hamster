//! Explicit native entry points into Studio's existing owning delivery commands.
use crate::{
    capabilities::Effect,
    workflows::{ContextQuery, WorkspaceAction, WorkspaceCommand},
};
use adam_protocol::SessionAuthContext;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkInspect {
    pub thread_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointEvidence {
    pub document_id: String,
    pub checkpoint_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkAnswerQuestion {
    pub thread_id: String,
    pub operation_id: String,
    pub expected_version: i64,
    pub question_id: String,
    pub answer: String,
}

pub(crate) fn marker(name: &str) -> Option<&'static str> {
    match name {
        "system_work_start" => Some("workspace.action.build"),
        "system_work_answer_question" => Some("workspace.action.answer_question"),
        _ => None,
    }
}

pub(crate) fn effect(name: &str) -> Option<Effect> {
    match name {
        "system_work_start" | "system_work_answer_question" => Some(Effect::Execute),
        "system_work_inspect" | "system_checkpoint_evidence" => Some(Effect::Read),
        _ => None,
    }
}

pub(crate) fn admitted(name: &str, capabilities: &[String]) -> bool {
    if name == "system_work_start" {
        return false;
    }
    marker(name).is_none_or(|marker| {
        capabilities.iter().any(|cap| cap == marker)
            && capabilities.iter().any(|cap| cap == "workspace.command")
    })
}

/// Resolver callbacks lack a trusted parent. A grant-bound session keeps its
/// existing generic commands; these new execution shims require ordinary human discovery.
pub(crate) fn catalog_admitted(
    name: &str,
    capabilities: Option<&[String]>,
    auth: &SessionAuthContext,
) -> bool {
    if name == "system_work_start" {
        return false;
    }
    if marker(name).is_none() {
        return true;
    }
    match capabilities {
        Some(capabilities) => admitted(name, capabilities),
        None => {
            matches!(auth.authenticator.as_str(), "studio-service")
                && auth.principal_type == "service"
                && !auth.attributes.contains_key("studio_external_grant_id")
        }
    }
}

pub(crate) fn arguments(name: &str, input: Value) -> anyhow::Result<Value> {
    let command = match name {
        // A question takes Chief's shape; Studio stores it as one text (`Question`).
        "team_question" => {
            let input: crate::knowledge_files::Question = serde_json::from_value(input)?;
            return input.studio_arguments();
        }
        "system_work_inspect" => {
            let input: WorkInspect = serde_json::from_value(input)?;
            return Ok(serde_json::to_value(ContextQuery::ThreadDelivery {
                id: input.thread_id,
            })?);
        }
        "system_checkpoint_evidence" => {
            let input: CheckpointEvidence = serde_json::from_value(input)?;
            return Ok(serde_json::to_value(ContextQuery::DocumentRevision {
                id: input.document_id,
                checkpoint_id: input.checkpoint_id,
            })?);
        }
        "system_work_start" => anyhow::bail!("Start delivery from an accepted scope."),
        // Studio answers a missing investigation as one the member may not see.
        "signals_investigate"
            if matches!(input["action"].as_str(), Some("query" | "complete"))
                && input["investigationId"].is_null() =>
        {
            anyhow::bail!(
                "Nothing was read or changed: query and complete need `investigationId`. \
                 Send the ID that claim returned, or call claim first."
            )
        }
        "system_work_answer_question" => {
            let input: WorkAnswerQuestion = serde_json::from_value(input)?;
            WorkspaceCommand {
                thread_id: input.thread_id,
                operation_id: input.operation_id,
                expected_version: input.expected_version,
                command: WorkspaceAction::AnswerQuestion {
                    question_id: input.question_id,
                    answer: input.answer,
                },
            }
        }
        _ => return Ok(input),
    };
    let mut body = command.body();
    body["threadId"] = json!(command.thread_id);
    Ok(body)
}

pub(crate) fn command_result(name: &str, result: Value) -> Value {
    if matches!(name, "system_workspace_command" | "system_work_inspect") {
        return compact_workspace_result(&result);
    }
    if marker(name).is_none() {
        return result;
    }
    // These are fields from the owning response, not a fabricated operation receipt.
    json!({"id":result["id"],"version":result["version"],"phase":result["phase"],
        "runId":result["runId"],"state":result["state"]})
}

pub(crate) fn tool_result(name: &str, result: Value) -> anyhow::Result<Value> {
    if name == "system_checkpoint_evidence" {
        checkpoint_evidence(&result)
    } else {
        Ok(command_result(name, result))
    }
}

fn pick(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| value.get(*key).map(|value| ((*key).into(), value.clone())))
            .collect(),
    )
}

/// Metadata projection only. It cannot manufacture confirmation of a command;
/// callers retain their submitted operation identity and reconcile with Studio.
fn compact_workspace_result(result: &Value) -> Value {
    // Preserve unexpected non-projection responses (including errors) verbatim.
    if !result["id"].is_string() || !result["version"].is_number() || result["success"] == false {
        return result.clone();
    }
    let mut compact = pick(
        result,
        &[
            "id",
            "orgId",
            "projectId",
            "version",
            "phase",
            "state",
            "status",
            "runId",
            "revision",
            "approvedRevision",
            "operationId",
            "receipt",
            "receiptRefs",
            "sourceRefs",
            "context",
            "reconciliation",
            "reconcileOnly",
            "runtimeOwner",
            "error",
            "errors",
            "executionArtifactVersions",
            "projectBinding",
            "acceptanceOperationId",
            "release",
        ],
    );
    if let Some(backend) = result.get("backend") {
        compact["backend"] = pick(
            backend,
            &[
                "status",
                "error",
                "errors",
                "inputsPending",
                "sourceStatus",
                "feedback",
                "retry",
                "answerQuestion",
                "answer",
                "question",
                "questionRoute",
                "rootRun",
                "submission",
                "artifactVersions",
                "operationId",
                "receipt",
                "reconciliation",
                "preview",
                "checkpoint",
                "acceptance",
                "acceptanceEligible",
                "release",
                "pipeline",
            ],
        );
        if let Some(summary) = backend.get("summary") {
            compact["backend"]["summary"] = pick(
                summary,
                &[
                    "status",
                    "error",
                    "errors",
                    "pipeline",
                    "questions_pending",
                    "terminal",
                ],
            );
            if let Some(run) = summary.get("run") {
                compact["backend"]["summary"]["run"] = pick(
                    run,
                    &[
                        "run_id",
                        "task",
                        "project_id",
                        "tenant_id",
                        "thread_id",
                        "brief_id",
                        "status",
                        "phase",
                        "step",
                        "branch",
                        "commit",
                        "checkpoint",
                        "pipeline",
                    ],
                );
            }
            for name in ["questions", "steps"] {
                if let Some(values) = summary[name].as_array() {
                    let keys: &[&str] = if name == "questions" {
                        &[
                            "id",
                            "task",
                            "status",
                            "state",
                            "error",
                            "errors",
                            "question",
                            "text",
                            "human_only",
                        ]
                    } else {
                        &[
                            "id", "task", "name", "status", "state", "error", "errors", "attempts",
                        ]
                    };
                    compact["backend"]["summary"][name] = json!(
                        values
                            .iter()
                            .map(|value| {
                                if value.is_object() {
                                    pick(value, keys)
                                } else {
                                    value.clone()
                                }
                            })
                            .collect::<Vec<_>>()
                    );
                } else if let Some(value) = summary.get(name) {
                    compact["backend"]["summary"][name] = value.clone();
                }
            }
        }
    }
    {
        if let Some(values) = result["discussions"].as_array() {
            compact["discussions"] = json!(
                values
                    .iter()
                    .take(64)
                    .map(|value| pick(
                        value,
                        &[
                            "id",
                            "documentId",
                            "version",
                            "checkpointId",
                            "sequence",
                            "kind",
                            "status",
                        ]
                    ))
                    .collect::<Vec<_>>()
            );
            compact["discussionsCount"] = json!(values.len());
            compact["discussionsOmittedCount"] = json!(values.len().saturating_sub(64));
        }
    }
    compact_artifacts(result, &mut compact);
    let questions = result
        .get("questions")
        .unwrap_or(&result["lifecycle"]["questions"]);
    if let Some(values) = questions.as_array() {
        let pending: Vec<_> = values
            .iter()
            .filter(|value| {
                !matches!(
                    value["status"].as_str(),
                    Some("answered" | "closed" | "cancelled" | "resolved")
                )
            })
            .map(|value| {
                pick(
                    value,
                    &[
                        "id",
                        "versionId",
                        "text",
                        "assigneeId",
                        "status",
                        "at",
                        "receipt",
                        "evidence",
                        "human_only",
                    ],
                )
            })
            .collect();
        compact["questionsCount"] = json!(values.len());
        compact["questionsOmittedCount"] = json!(values.len() - pending.len());
        compact["questions"] = json!(pending);
    }
    let current = result.get("currentVersion").or_else(|| {
        result["lifecycle"]["versions"]
            .as_array()?
            .iter()
            .find(|v| v["id"] == result["lifecycle"]["currentVersionId"])
    });
    if let Some(current) = current {
        compact["currentVersion"] = pick(
            current,
            &[
                "id",
                "number",
                "commit",
                "previewId",
                "artifactDigest",
                "artifactVersions",
                "at",
            ],
        );
    }
    compact
}

fn compact_artifacts(result: &Value, compact: &mut Value) {
    let artifacts = result
        .get("artifacts")
        .unwrap_or(&result["records"]["artifacts"]);
    if let Some(values) = artifacts.as_array() {
        compact["artifacts"] = json!(
            values
                .iter()
                .take(64)
                .map(|artifact| {
                    let mut metadata = pick(
                        artifact,
                        &[
                            "id",
                            "documentId",
                            "version",
                            "checkpointId",
                            "sequence",
                            "kind",
                            "status",
                        ],
                    );
                    if let Some(reviews) = artifact["reviews"].as_array() {
                        let current: Vec<_> = reviews
                            .iter()
                            .filter(|review| {
                                artifact["version"].is_null()
                                    || review["version"].is_null()
                                    || review["version"] == artifact["version"]
                            })
                            .map(|review| {
                                pick(
                                    review,
                                    &[
                                        "id",
                                        "reviewerId",
                                        "requestedBy",
                                        "checkpointId",
                                        "version",
                                        "status",
                                        "at",
                                        "decidedAt",
                                    ],
                                )
                            })
                            .collect();
                        metadata["reviewsCount"] = json!(reviews.len());
                        metadata["reviewsOmittedCount"] = json!(reviews.len() - current.len());
                        metadata["reviews"] = json!(current);
                    }
                    metadata
                })
                .collect::<Vec<_>>()
        );
        compact["artifactsCount"] = json!(values.len());
        compact["artifactsOmittedCount"] = json!(values.len().saturating_sub(64));
    }
}

/// Object key order is not document content. Array order and every scalar are.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let sorted: std::collections::BTreeMap<_, _> = object
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
        value => value.clone(),
    }
}

fn digest(value: &Value) -> anyhow::Result<String> {
    Ok(format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&canonical(value))?)
    ))
}

fn checkpoint_evidence(result: &Value) -> anyhow::Result<Value> {
    anyhow::ensure!(
        result["id"].is_string()
            && result["documentId"].is_string()
            && result["sequence"].is_i64()
            && result.get("document").is_some()
            && result["body"].is_string(),
        "Owning checkpoint snapshot is incomplete"
    );
    let mut evidence = pick(
        result,
        &["documentId", "sequence", "version", "context", "sourceRefs"],
    );
    evidence["checkpointId"] = result["id"].clone();
    evidence["documentDigest"] = json!(digest(&result["document"])?);
    evidence["bodyDigest"] = json!(digest(&result["body"])?);
    evidence["contentDigest"] = json!(digest(&json!({
        "documentId":result["documentId"], "document":result["document"], "body":result["body"],
    }))?);
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adam_protocol::AuthAttributeValue;

    #[test]
    fn an_investigation_step_without_its_id_says_where_to_get_it() {
        let call = |action: &str, id: Value| {
            arguments(
                "signals_investigate",
                json!({"operationId":"op","action":action,"investigationId":id,"payload":{}}),
            )
        };
        for action in ["query", "complete"] {
            let refusal = call(action, Value::Null).unwrap_err().to_string();
            assert!(refusal.contains("the ID that claim returned"), "{refusal}");
            assert!(call(action, json!("investigation")).is_ok());
        }
        for action in ["claim", "errors"] {
            assert!(call(action, Value::Null).is_ok());
        }
    }

    #[test]
    fn checkpoint_evidence_compares_content_without_claiming_review_or_version() {
        let first = json!({"id":"checkpoint-a","documentId":"doc","sequence":12,
            "document":{"type":"doc","attrs":{"a":1,"b":2}},"body":"Actual body"});
        let second = json!({"id":"checkpoint-b","documentId":"doc","sequence":13,
            "document":{"attrs":{"b":2,"a":1},"type":"doc"},"body":"Actual body"});
        let a = checkpoint_evidence(&first).unwrap();
        let b = checkpoint_evidence(&second).unwrap();
        assert_eq!(a["contentDigest"], b["contentDigest"]);
        assert_eq!(a["checkpointId"], "checkpoint-a");
        assert_eq!(a["sequence"], 12);
        assert!(a.get("version").is_none());
        assert!(a.get("approved").is_none());
        for field in ["body", "document", "documentId"] {
            let mut changed = first.clone();
            changed[field] = json!("Different");
            assert_ne!(
                a["contentDigest"],
                checkpoint_evidence(&changed).unwrap()["contentDigest"]
            );
        }
        assert!(checkpoint_evidence(&json!({"id":"cp","documentId":"doc"})).is_err());
    }

    #[test]
    fn workspace_result_omits_bodies_but_preserves_owner_evidence() {
        let error = json!({"message":"Owning failure","reconcileOperationId":"op"});
        let result = json!({"id":"work","version":14,"runId":"original-run","phase":"building",
            "operationId":"op","error":error,"status":"uncertain",
            "context":{"sourceRefs":[{"resourceId":"work","version":14}]},
            "messages":[{"body":"a".repeat(120000)}],"brief":"b".repeat(120000),
            "records":{"artifacts":[{"id":"artifact","documentId":"doc","version":2,"body":"c".repeat(120000)}]},
            "backend":{"status":"uncertain","error":"Keep this failure","feedback":{"id":"mail","task":"original-run"},
                "summary":{"status":"blocked","run":{"run_id":"original-run"},"steps":[{"text":"d".repeat(120000)}]}}});
        let compact = command_result("system_workspace_command", result.clone());
        assert!(serde_json::to_vec(&compact).unwrap().len() < 4096);
        for field in [
            "id",
            "version",
            "runId",
            "phase",
            "operationId",
            "error",
            "status",
            "context",
        ] {
            assert_eq!(compact[field], result[field], "{field}");
        }
        assert_eq!(
            compact["backend"]["feedback"],
            result["backend"]["feedback"]
        );
        assert_eq!(compact["backend"]["error"], result["backend"]["error"]);
        assert_eq!(compact["artifacts"][0]["documentId"], "doc");
        assert_eq!(command_result("unrelated", result.clone()), result);
    }

    #[test]
    fn work_inspection_keeps_pending_questions_reviews_and_actual_delivery_receipts() {
        let receipt = json!({"rootRun":"run","questionTask":"child","question":{"id":"backend-question","task":"child"},
            "route":{"question":"backend-question","origin":"child","target":"chief","human_only":false}});
        let review = json!({"id":"review","reviewerId":"human","version":2,"checkpointId":"reviewed","status":"approved"});
        let result = json!({"id":"work","version":13,"runId":"run", "projectBinding":{"backendProjectId":"project"},
            "records":{"artifacts":[{"documentId":"doc","version":2,"body":"body".repeat(100000),
                "reviews":[review,{"id":"old-review","version":1,"status":"approved"}]}]},
            "lifecycle":{"currentVersionId":"current","questions":[
                {"id":"question","text":"Which input?","assigneeId":"chief","status":"open","receipt":receipt},
                {"id":"old-question","status":"answered"}],
                "versions":[{"id":"current","commit":"sha","artifactVersions":[{"documentId":"doc","version":2}]}]},
            "backend":{"answer":{"id":"answer-operation"},"question":{"id":"backend-question"},"questionRoute":receipt["route"],
                "rootRun":"run","submission":{"id":"submit"},"artifactVersions":[{"documentId":"doc","version":2}],
                "summary":{"status":"running","steps":[{"id":"implement","status":"running","transcript":"x".repeat(100000)}],
                    "questions":[{"id":"backend-question","status":"open"}],"run":{"run_id":"run","pipeline":"pinned"}},
                "preview":{"preview_id":"preview"},"checkpoint":{"payload":{"validation_id":"validation"}},
                "acceptance":{"operationId":"accept"},"release":{"release_id":"release"}}});
        for name in ["system_work_inspect", "system_workspace_command"] {
            let compact = command_result(name, result.clone());
            assert!(serde_json::to_vec(&compact).unwrap().len() < 4096);
            assert_eq!(compact["questions"][0]["receipt"], receipt);
            assert_eq!(compact["questions"][0]["text"], "Which input?");
            assert_eq!(compact["questionsOmittedCount"], 1);
            assert_eq!(compact["artifacts"][0]["reviews"], json!([review]));
            assert_eq!(compact["artifacts"][0]["reviewsOmittedCount"], 1);
            assert_eq!(compact["currentVersion"]["commit"], "sha");
            for field in [
                "answer",
                "question",
                "questionRoute",
                "rootRun",
                "submission",
                "artifactVersions",
                "preview",
                "checkpoint",
                "acceptance",
                "release",
            ] {
                assert_eq!(
                    compact["backend"][field], result["backend"][field],
                    "{field}"
                );
            }
            assert_eq!(
                compact["backend"]["summary"]["steps"][0]["status"],
                "running"
            );
        }
        let denied = json!({"id":"work","version":13,"success":false,"error":"Denied","message":"Reconcile op","operationId":"op"});
        assert_eq!(
            command_result("system_workspace_command", denied.clone()),
            denied
        );
    }

    #[test]
    fn wrappers_keep_exact_owning_commands_and_reconciliation_identity() {
        assert_eq!(
            arguments(
                "system_checkpoint_evidence",
                json!({"documentId":"doc","checkpointId":"checkpoint"})
            )
            .unwrap(),
            json!({"kind":"document_revision","id":"doc","checkpointId":"checkpoint"})
        );
        let start = json!({"threadId":"owning-thread","operationId":"lost-start-reply","expectedVersion":9});
        assert!(arguments("system_work_start", start).is_err());
        assert!(
            serde_json::from_value::<WorkspaceAction>(json!({"action":"build","payload":{}}))
                .is_err()
        );
        assert_eq!(arguments("system_work_answer_question", json!({"threadId":"thread","operationId":"answer-op","expectedVersion":10,"questionId":"owning-question","answer":"Exact worker answer"})).unwrap(),
            json!({"threadId":"thread","operationId":"answer-op","expectedVersion":10,"action":"answer_question","payload":{"questionId":"owning-question","answer":"Exact worker answer"}}));
        assert_eq!(
            arguments("system_work_inspect", json!({"threadId":"thread"})).unwrap(),
            json!({"kind":"thread_delivery","id":"thread"})
        );
        for key in ["actorId", "human", "runId", "approved"] {
            let mut forged = json!({"threadId":"thread","operationId":"op","expectedVersion":1,"questionId":"q","answer":"yes"});
            forged[key] = json!(true);
            assert!(arguments("system_work_answer_question", forged).is_err());
        }
    }

    #[test]
    fn exact_server_action_markers_are_required_for_execute_wrappers() {
        let broad = vec!["workspace.command".into()];
        assert!(!admitted("system_work_start", &broad));
        assert!(!admitted("system_work_answer_question", &broad));
        let build = vec!["workspace.command".into(), "workspace.action.build".into()];
        assert!(!admitted("system_work_start", &build));
        assert!(!admitted("system_work_answer_question", &build));
        assert!(!admitted(
            "system_work_start",
            &["workspace.action.build".into()]
        ));
        assert_eq!(effect("system_work_start"), Some(Effect::Execute));
        assert_eq!(effect("system_work_inspect"), Some(Effect::Read));
        assert_eq!(effect("system_checkpoint_evidence"), Some(Effect::Read));
        let mut auth = SessionAuthContext {
            authenticator: "studio-service".into(),
            principal_type: "service".into(),
            principal_id: "trusted-fixture".into(),
            attributes: Default::default(),
            issuer: None,
            subject: None,
        };
        assert!(!catalog_admitted("system_work_start", None, &auth));
        auth.attributes.insert(
            "studio_external_grant_id".into(),
            AuthAttributeValue::One("grant".into()),
        );
        assert!(!catalog_admitted("system_work_start", None, &auth));
        assert!(catalog_admitted("system_work_inspect", None, &auth));
        assert!(!catalog_admitted("system_work_start", Some(&build), &auth));
    }
}
