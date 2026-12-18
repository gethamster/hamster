//! One authorized read of a feature's knowledge and recorded delivery state.
use super::{decisions::Viewer, *};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    id: Uuid,
}

pub(super) async fn read(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Value> {
    overview(state, Viewer::External(grant), args).await
}

pub(crate) async fn read_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    overview(state, Viewer::Native(context), args).await
}

async fn knowledge(
    state: &AppState,
    viewer: &Viewer<'_>,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match viewer {
        Viewer::External(grant) => {
            crate::knowledge_files::execute(state, grant, operation, args).await
        }
        Viewer::Native(context) => {
            crate::knowledge_files::execute_native(state, context, operation, args).await
        }
    }
}

fn read_with(path: String) -> Value {
    json!({"tool":"read","arguments":{"path":path}})
}

async fn overview(state: &AppState, viewer: Viewer<'_>, args: &Value) -> AppResult<Value> {
    let query: Query = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Provide a feature or scope document ID.".into()))?;
    viewer.authorize(state).await?;
    let (actor, org, project) = viewer.ids()?;
    let mut feature = knowledge(state, &viewer, "knowledge.get", &json!({"id":query.id})).await?;
    if !matches!(
        feature["document"]["type"].as_str(),
        Some("feature" | "scope")
    ) {
        return Err(AppError::Invalid(
            "Choose a feature or scope document.".into(),
        ));
    }
    let revision = feature["revision"].clone();
    let mut context = knowledge(
        state,
        &viewer,
        "knowledge.context",
        &json!({"request":feature["document"]["title"],"seeds":[query.id],"revision":revision}),
    )
    .await?;
    feature["readWith"] = read_with(format!("knowledge/{}", query.id));
    feature["mcpApp"] = json!({"tool":"show_decision","arguments":{"document_id":query.id}});
    for group in [
        "applicableDecisions",
        "method",
        "openProposals",
        "documents",
        "historical",
    ] {
        for item in context[group].as_array_mut().into_iter().flatten() {
            if let Some(id) = item["id"].as_str().map(str::to_owned) {
                item["readWith"] = read_with(format!(
                    "knowledge/{id}?revision={}",
                    revision.as_str().unwrap_or_default()
                ));
                item["studioUrl"] = json!(crate::system_mcp::links::document(
                    state.config.origin(),
                    project,
                    &id
                ));
                item["mcpApp"] = json!({"tool":"show_decision","arguments":{"document_id":id}});
            }
        }
    }
    let related: Vec<Uuid> = context["relatedWork"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["threadId"].as_str()?.parse().ok())
        .collect();
    // An exact bound scope is authoritative; lexical related work is labeled separately.
    // Query IDs only, then apply the owning thread checks before disclosing any state.
    let candidates = sqlx::query("SELECT thread_id,scope_binding->'scope'->>'id'=$3 AS exact FROM team_work WHERE org_id=$1 AND project_id=$2 AND (scope_binding->'scope'->>'id'=$3 OR thread_id=ANY($4)) ORDER BY updated_at DESC,thread_id")
        .bind(org).bind(project).bind(query.id.to_string()).bind(&related)
        .fetch_all(&state.pool).await?;
    let mut threads = Vec::new();
    let mut omitted = 0;
    let mut unavailable = Vec::new();
    for row in candidates {
        let thread: Uuid = row.get("thread_id");
        let authorized = match &viewer {
            Viewer::External(grant) => {
                crate::team_work::pending_questions(state, grant, thread).await
            }
            Viewer::Native(context) => {
                crate::team_work::pending_questions_native(state, context, thread).await
            }
        };
        match authorized {
            Ok(_) => {}
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(error) => return Err(error),
        }
        if threads.len() >= 20 {
            omitted += 1;
            continue;
        }
        let mut detail = crate::team_work::status(state, actor, org, thread).await?;
        let mut source_visible = true;
        if let Viewer::Native(context) = &viewer {
            for member in &context.audience {
                source_visible &=
                    crate::workspace::source_access(state, *member, org, thread).await?;
            }
        }
        if source_visible {
            crate::team_work::add_source_changes(state, actor, org, project, thread, &mut detail)
                .await;
        } else {
            detail[crate::team_work::CHANGE_UNAVAILABLE] = json!(true);
        }
        if detail[crate::team_work::CHANGE_UNAVAILABLE] == true {
            unavailable.push(json!({"kind":"sourceChanges","threadId":thread}));
        }
        detail["association"] = json!(if row.get::<Option<bool>, _>("exact") == Some(true) {
            "boundScope"
        } else {
            "relatedKnowledgeContext"
        });
        detail["readWith"] = read_with(format!("threads/{thread}"));
        detail["mcpApp"] = json!({"tool":"show_thread","arguments":{"thread_id":thread}});
        detail["studioUrl"] = json!(format!(
            "{}/threads/{thread}",
            state.config.origin().trim_end_matches('/')
        ));
        let mut changes = guidance_changes(&detail["scopeBinding"], &context);
        if row.get::<Option<bool>, _>("exact") == Some(true)
            && let Some(content) = feature["document"]["content"].as_str()
        {
            let current = format!("{:x}", Sha256::digest(content.as_bytes()));
            if detail["scopeBinding"]["scope"]["contentSha256"].as_str() != Some(&current) {
                changes.push(json!({"kind":"scopeChanged","bound":detail["scopeBinding"]["scope"],"current":feature["document"]}));
            }
        }
        detail["guidanceChanges"] = json!(changes);
        detail["requiresReconciliation"] = json!(
            detail["guidanceChanges"]
                .as_array()
                .is_some_and(|changes| !changes.is_empty())
        );
        threads.push(detail);
    }
    let decisions =
        super::decisions::overview(state, viewer, &json!({"limit":100,"detail":"full"})).await?;
    if decisions["complete"] == false {
        unavailable.push(json!({"kind":"projectQuestions","details":decisions["unavailable"]}));
    }
    let thread_ids: BTreeSet<_> = threads
        .iter()
        .filter_map(|t| t["threadId"].as_str())
        .collect();
    let mut applicable: BTreeSet<String> = BTreeSet::from([query.id.to_string()]);
    for group in [
        "applicableDecisions",
        "method",
        "openProposals",
        "documents",
        "historical",
    ] {
        for item in context[group].as_array().into_iter().flatten() {
            if let Some(id) = item["id"].as_str() {
                applicable.insert(id.to_owned());
            }
        }
    }
    let mut attention = json!({});
    let mut unlinked_questions = Vec::new();
    let mut collection_limits = json!({});
    for group in ["mine", "waitingOnOthers", "recent"] {
        let mut items = Vec::new();
        for item in decisions[group]["items"].as_array().into_iter().flatten() {
            if item["id"]
                .as_str()
                .is_some_and(|id| applicable.contains(id))
                || item["threadId"]
                    .as_str()
                    .is_some_and(|id| thread_ids.contains(id))
            {
                items.push(item.clone());
            } else if item.get("invocationId").is_some() {
                // Private requests have no authoritative feature link. Do not infer one
                // from their prompt or expose another conversation to resolve it.
                unlinked_questions.push(item.clone());
            }
        }
        attention[group] = json!(items);
        collection_limits[group] = json!({"total":decisions[group]["total"],"complete":decisions[group]["complete"],"offset":decisions[group]["offset"],"nextRead":decisions[group]["nextRead"]});
    }
    Ok(json!({
        "featureId":query.id,"projectId":project,"feature":feature,
        "knowledgeRevision":revision,"knowledgeContext":context,
        "threads":threads,"attention":attention,
        "unlinkedProjectQuestions":unlinked_questions,
        "observedAt":chrono::Utc::now(),"decisionSnapshot":decisions["snapshot"],
        "decisionKnowledgeRevision":decisions["knowledgeRevision"],
        "limits":{"threadsOmitted":omitted,"threadLimit":20,"relatedWorkSelection":"Related work is a bounded knowledge-context selection; only exact scope-bound threads are exhaustively considered. Other associations may be missing.",
            "decisionsComplete":decisions["complete"],"decisionCollections":collection_limits},
        "unavailable":unavailable,
        "readWith":read_with(format!("features/{}",query.id)),
        "guidance":"Recorded state only. Current guidance and a thread's bound baseline are separate; a mismatch requires assessment, not an automatic change. Delivery dispatch is not implementation, validation, Source approval or release. Read status and Source evidence for those claims. Unlinked project questions have no recorded feature association. Knowledge context exposes its selection limits; thread and decision limits are explicit. Reads never start, steer or resolve work. Missing rationale or implementation evidence remains unknown. Empty coding, validation or Source arrays mean no evidence is recorded here, not proof that no code, commits or work exists. Progress text may predate current state; preserve that distinction."
    }))
}

fn guidance_changes(binding: &Value, context: &Value) -> Vec<Value> {
    let mut changes = Vec::new();
    for (bound, current) in [("decisions", "applicableDecisions"), ("method", "method")] {
        let old: Vec<_> = binding[bound].as_array().into_iter().flatten().collect();
        let new: Vec<_> = context[current]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|record| record["id"] != binding["scope"]["id"])
            .collect();
        for record in &old {
            match new.iter().find(|item| item["id"] == record["id"]) {
                Some(item) if item["contentSha256"] == record["contentSha256"] => {}
                Some(item) => changes.push(json!({"kind":"changed","bound":record,"current":item})),
                None => changes.push(json!({"kind":"noLongerApplicable","bound":record})),
            }
        }
        for record in new {
            if !old.iter().any(|item| item["id"] == record["id"]) {
                changes.push(json!({"kind":"newlyApplicable","current":record}));
            }
        }
    }
    changes
}
