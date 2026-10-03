//! Owning Horde question routes decide whether an agent may answer. Browser
//! human attestation comes from the authenticated command handler, never payloads.
use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Answer {
    question_id: Uuid,
    answer: String,
}

fn route_question<'a>(pending: &'a Value, question: &str) -> Option<&'a Value> {
    pending
        .as_array()?
        .iter()
        .find(|route| route["question"] == question)
}

fn route_authority<'a>(
    route: &'a Value,
    root: &str,
    question: &str,
    origin: AnswerOrigin,
) -> AppResult<&'a str> {
    if route["question"].as_str() != Some(question)
        || route.get("target").is_none()
        || !(route["target"].is_null() || route["target"].as_str() == Some(root))
    {
        return Err(AppError::Forbidden);
    }
    let owner = route["origin"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(AppError::Forbidden)?;
    if origin == AnswerOrigin::Agent {
        let envelope: Value = match route["envelope"].as_str() {
            Some(raw) => serde_json::from_str(raw).map_err(|_| AppError::Forbidden)?,
            None => route["envelope"].clone(),
        };
        if !(route["human_only"] == 0 || route["human_only"] == false)
            || envelope["human_only"] != false
        {
            return Err(AppError::Forbidden);
        }
    }
    Ok(owner)
}

fn answer_request(root: &str, question: &str, text: &str, origin: AnswerOrigin) -> Value {
    let request = json!({"task":root,"question":question,"answer":text});
    if origin == AnswerOrigin::BrowserHuman {
        json!({"human":true, "task":root,"question":question,"answer":text})
    } else {
        request
    }
}

async fn inspect_question(
    clients: &Clients,
    scope: &Scope,
    task: &str,
    question: &str,
) -> AppResult<Value> {
    let inspected = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "inspect",
            &json!({"task":task}),
        )
        .await?;
    if inspected["task"]["id"].as_str() != Some(task) {
        return Err(AppError::Unavailable(
            "Question inspection belongs to another Run.".into(),
        ));
    }
    inspected["questions"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["id"] == question && item["task"] == task)
        })
        .cloned()
        .ok_or(AppError::NotFound)
}

pub(super) async fn answer(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    operation: &str,
    origin: AnswerOrigin,
) -> AppResult<Value> {
    let input: Answer = serde_json::from_value(payload.clone())
        .map_err(|_| AppError::Invalid("Provide a question ID and answer.".into()))?;
    if input.answer.trim().is_empty() || input.answer.len() > 10000 {
        return Err(AppError::Invalid(
            "Enter an answer under 10,000 bytes.".into(),
        ));
    }
    let root = run(state, scope).await?;
    let question: Option<String> = sqlx::query_scalar("SELECT backend_id FROM workspace_questions WHERE thread_id=$1 AND id=$2 AND status IN ('open','answered') AND assignee_id=$3")
        .bind(scope.id).bind(input.question_id).bind(actor).fetch_optional(&state.pool).await?.flatten();
    let question = question.ok_or(AppError::Forbidden)?;
    let request = answer_request(&root, &question, &input.answer, origin);
    let frozen = match operations::frozen_request(state, scope.org, actor, operation, None).await? {
        Some(frozen) => frozen,
        None => {
            let pending = clients
                .horde(
                    &scope.backend_project,
                    &scope.tenant,
                    "pending_questions",
                    &json!({"task":root}),
                )
                .await?;
            let route = route_question(&pending, &question);
            let owner = match route {
                Some(route) => route_authority(route, &root, &question, origin)?,
                None if origin == AnswerOrigin::BrowserHuman => root.as_str(),
                None => return Err(AppError::Forbidden),
            };
            // For legacy, unclassified questions only the browser may answer;
            // inspect proves it belongs to this root before freezing its identity.
            inspect_question(clients, scope, owner, &question).await?;
            let proposed = json!({"request":request,"questionTask":owner,"route":route});
            operations::frozen_request(state, scope.org, actor, operation, Some(&proposed))
                .await?
                .ok_or_else(|| {
                    AppError::Unavailable("Question identity could not be reserved.".into())
                })?
        }
    };
    if frozen["request"] != request {
        return Err(AppError::Conflict(
            "Reconcile the original question, Run and answering origin.".into(),
        ));
    }
    let owner = frozen["questionTask"].as_str().ok_or(AppError::Forbidden)?;
    if origin == AnswerOrigin::Agent
        && route_authority(&frozen["route"], &root, &question, origin)? != owner
    {
        return Err(AppError::Forbidden);
    }
    let current = inspect_question(clients, scope, owner, &question).await?;
    let evidence = if !current["answer"].is_null() {
        if current["answer"] != input.answer {
            return Err(AppError::Conflict(
                "This question already has a different answer.".into(),
            ));
        }
        None
    } else {
        let receipt = clients
            .horde(
                &scope.backend_project,
                &scope.tenant,
                "answer_question",
                &request,
            )
            .await?;
        if receipt["answered"] != true {
            return Err(AppError::Unavailable(
                "The owning answer receipt needs reconciliation.".into(),
            ));
        }
        Some(receipt)
    };
    let actual = inspect_question(clients, scope, owner, &question).await?;
    if actual["answer"] != input.answer {
        return Err(AppError::Unavailable(
            "The owning question answer needs reconciliation.".into(),
        ));
    }
    let proof =
        json!({"question":actual,"route":frozen["route"],"rootRun":root,"questionTask":owner});
    sqlx::query("UPDATE workspace_questions SET answer=$3,status='answered',evidence=$4 WHERE thread_id=$1 AND id=$2 AND backend_id=$5 AND assignee_id=$6")
        .bind(scope.id).bind(input.question_id).bind(&input.answer).bind(&proof).bind(&question).bind(actor).execute(&state.pool).await?;
    Ok(
        json!({"backend":{"answer":evidence,"question":actual,"questionRoute":frozen["route"],"rootRun":root}}),
    )
}

/// Merge root questions with the existing owning caller-route query. Child
/// questions keep their exact backend identity and owner task in the evidence.
pub(super) async fn project(
    state: &AppState,
    scope: &Scope,
    clients: &Clients,
    root: &str,
) -> AppResult<()> {
    let inspected = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "inspect",
            &json!({"task":root}),
        )
        .await?;
    if inspected["task"]["id"] != root {
        return Err(AppError::Unavailable(
            "Question inspection belongs to another Run.".into(),
        ));
    }
    let pending = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "pending_questions",
            &json!({"task":root}),
        )
        .await?;
    let routes = pending
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Question routes are unavailable.".into()))?;
    if routes.len() > 1000 {
        return Err(AppError::Unavailable(
            "Question routes exceed the supported bound.".into(),
        ));
    }
    let mut questions = inspected["questions"]
        .as_array()
        .cloned()
        .ok_or_else(|| AppError::Unavailable("Owning questions are unavailable.".into()))?;
    for route in routes {
        let backend_id = route["question"].as_str().ok_or(AppError::Forbidden)?;
        let owner = route_authority(route, root, backend_id, AnswerOrigin::BrowserHuman)?;
        if !questions.iter().any(|q| q["id"] == backend_id) {
            questions.push(json!({"id":backend_id,"task":owner,"question":route["body"],"answer":route["answer"]}));
        }
    }
    for question in questions {
        let backend_id = question["id"].as_str().ok_or(AppError::Forbidden)?;
        let route = route_question(&pending, backend_id);
        if question["task"] != root && route.is_none() {
            return Err(AppError::Forbidden);
        }
        let digest = Sha256::digest(format!("{}:{backend_id}", scope.id));
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&digest[..16]);
        let id = Uuid::from_bytes(bytes);
        let text = question["question"]
            .as_str()
            .ok_or_else(|| AppError::Unavailable("Question text is unavailable.".into()))?;
        let answer = question["answer"].as_str();
        let evidence = json!({"question":question,"route":route,"rootRun":root,"questionTask":question["task"]});
        sqlx::query("INSERT INTO workspace_questions(id,thread_id,backend_id,text,answer,status,evidence,assignee_id) VALUES($1,$2,$3,$4,$5,$6,$7,(SELECT user_id FROM workspace_thread_members WHERE thread_id=$2 AND role='owner' ORDER BY user_id LIMIT 1)) ON CONFLICT(id) DO UPDATE SET answer=EXCLUDED.answer,status=EXCLUDED.status,evidence=EXCLUDED.evidence")
            .bind(id).bind(scope.id).bind(backend_id).bind(text).bind(answer).bind(if answer.is_some(){"answered"}else{"open"}).bind(evidence).execute(&state.pool).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn answering_origin_never_attests_a_human_through_agent_identity() {
        let route = json!({"question":"q","origin":"child","target":null,"human_only":0,"envelope":"{\"human_only\":false}"});
        assert_eq!(
            route_authority(&route, "root", "q", AnswerOrigin::Agent).unwrap(),
            "child"
        );
        let agent = answer_request("root", "q", "Actual answer", AnswerOrigin::Agent);
        assert!(agent.get("human").is_none());
        let human = answer_request("root", "q", "Actual answer", AnswerOrigin::BrowserHuman);
        assert_eq!(human["human"], true);
        assert_ne!(agent, human);
        for protected in [
            json!({}),
            json!({"human_only":1}),
            json!({"human_only":false,"envelope":{"human_only":true}}),
        ] {
            let mut guarded = route.clone();
            if protected.as_object().unwrap().is_empty() {
                guarded.as_object_mut().unwrap().remove("human_only");
            } else {
                for (key, value) in protected.as_object().unwrap() {
                    guarded[key] = value.clone();
                }
            }
            assert!(route_authority(&guarded, "root", "q", AnswerOrigin::Agent).is_err());
        }
        assert!(
            serde_json::from_value::<Answer>(
                json!({"questionId":Uuid::new_v4(),"answer":"yes","human":true})
            )
            .is_err()
        );
    }
}
