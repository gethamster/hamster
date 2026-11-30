//! A direct, authorization-preserving overview of choices and requests for input.
use super::*;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    group: Option<String>,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
    snapshot: Option<String>,
}

fn call(tool: &str, path: String) -> Value {
    json!({"tool":tool,"arguments":{"path":path}})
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

pub(super) enum Viewer<'a> {
    External(&'a Grant),
    Native(&'a crate::intelligence::ExecutionContext),
}

impl Viewer<'_> {
    pub(super) fn ids(&self) -> AppResult<(Uuid, Uuid, Uuid)> {
        match self {
            Self::External(g) => Ok((g.actor_id, g.org_id, g.project_id)),
            Self::Native(c) => Ok((
                c.actor_id,
                c.organization_id,
                c.project_id.ok_or_else(|| {
                    AppError::Invalid("Select a project to read outstanding decisions.".into())
                })?,
            )),
        }
    }

    pub(super) async fn authorize(&self, state: &AppState) -> AppResult<()> {
        let (actor, org, project) = self.ids()?;
        match self {
            Self::External(g) => {
                let live = crate::agent_access::active_grant(state, g.id, project).await?;
                if (live.actor_id, live.org_id, live.project_id) != (actor, org, project) {
                    return Err(AppError::Forbidden);
                }
                state.authz.check(actor, org, project, "read").await
            }
            Self::Native(c) => {
                let mut tx = state.pool.begin().await?;
                crate::intelligence::knowledge::guard(state, &mut tx, c, project, "read", true)
                    .await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }
}

pub(super) async fn overview(
    state: &AppState,
    viewer: Viewer<'_>,
    args: &Value,
) -> AppResult<Value> {
    let (actor, org, project) = viewer.ids()?;
    let query: Query = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid("Provide an optional group, limit, offset and snapshot.".into())
    })?;
    let names = ["mine", "waitingOnOthers", "recent"];
    if query.group.as_deref().is_some_and(|g| !names.contains(&g))
        || (query.offset > 0 && (query.group.is_none() || query.snapshot.is_none()))
    {
        return Err(AppError::Invalid(
            "Use a returned nextRead to continue a decision group.".into(),
        ));
    }
    viewer.authorize(state).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let mut groups: BTreeMap<&str, Vec<Value>> =
        names.into_iter().map(|name| (name, vec![])).collect();
    let mut knowledge = match &viewer {
        Viewer::External(g) => crate::knowledge_files::decision_items::read(state, g).await?,
        Viewer::Native(c) => crate::knowledge_files::decision_items::read_native(state, c).await?,
    };
    let revision = knowledge["revision"].clone();
    let raw_items: Vec<Value> = knowledge["items"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .map(Value::take)
        .collect();
    let mut delivery_cache =
        LinkedDeliveriesCache::prefetch(state, org, project, &raw_items).await?;
    for mut item in raw_items {
        let id = item["id"].as_str().unwrap_or_default().to_owned();
        let pending = item["standing"] == "proposed";
        let deciders = item["deciders"].as_array().cloned().unwrap_or_default();
        let mine = if deciders.is_empty() {
            item["canDecide"] == true
        } else {
            deciders.iter().any(|id| id == &json!(actor))
        };
        item["waitingOn"] = if pending { json!(deciders) } else { json!([]) };
        item["readWith"] = call("read", format!("knowledge/{id}"));
        item["studioUrl"] = json!(crate::system_mcp::links::document(
            state.config.origin(),
            project,
            &id
        ));
        item["deliveryContext"] = delivery_cache.for_item(state, &viewer, &item).await?;
        let group = if !pending {
            "recent"
        } else if mine {
            "mine"
        } else {
            "waitingOnOthers"
        };
        groups.get_mut(group).expect("known group").push(item);
    }

    // A question whose work moved on ends before anything counts it as waiting.
    crate::intelligence::presentation::end_stale_questions(state, actor, org).await;
    // Candidate IDs only. The stored question view rechecks ownership or the live private route and
    // projects only that recipient's requests; never serialize another person's ask.
    let candidates = sqlx::query(&format!("SELECT DISTINCT c.id,c.creator_id FROM agent_conversations c JOIN intelligence_native_inputs i ON i.conversation_id=c.id WHERE c.org_id=$1 AND c.project_id=$2 AND c.creation_operation LIKE 'mcp-invocation-%' AND i.state='pending' AND (c.creator_id=$3 OR i.respondent_id=$3) AND NOT {} ORDER BY c.id", crate::integrations::conversations::questions::DISMISSED))
        .bind(org).bind(project).bind(actor).fetch_all(&state.pool).await?;
    let mut unavailable = Vec::new();
    for candidate in candidates {
        let id: Uuid = candidate.get("id");
        // A question whose session ended can no longer be answered: it is listed as ended, with
        // its dismissal, never as waiting for a recovery.
        let ended =
            crate::integrations::conversations::questions::ended(&state.pool, id, actor).await?;
        for question in &ended {
            let request_id = question["requestId"].as_str().unwrap_or_default();
            groups.get_mut("mine").expect("known group").push(json!({
                "id":format!("{id}/{request_id}"),"kind":"question","state":"ended",
                "invocationId":id,"requestId":request_id,"title":question["prompt"],"prompt":question["prompt"],
                "question":question["question"],"ending":question["ending"],
                "summary":question["reason"],"step":question["step"],
                "readWith":call("read",format!("discovery/{id}")),
                "followUpWith":call("message",format!("discovery/{id}?key=<key>")),
                "dismissWith":call("update",format!("discovery/{id}/requests/{request_id}/dismissal")),
            }));
        }
        let ask = match &viewer {
            Viewer::External(g) => external_requests(state, g, id).await,
            Viewer::Native(c) => native_requests(state, c, project, id).await,
        };
        let ask = match ask {
            Ok(ask) => ask,
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(AppError::Unavailable(_)) => {
                let creator: Uuid = candidate.get("creator_id");
                // A failed private route grants no disclosure. Only the owner,
                // alone or in an owner-only native audience, sees its limitation.
                let owner_only = match &viewer {
                    Viewer::External(g) => g.actor_id == creator,
                    Viewer::Native(c) => std::iter::once(&c.actor_id)
                        .chain(c.audience.iter())
                        .all(|actor| *actor == creator),
                };
                if owner_only && ended.is_empty() {
                    unavailable.push(json!({"invocationId":id,"kind":"question",
                        "reason":"Recorded questions await recovery of their Discovery session.",
                        "readWith":call("read",format!("discovery/{id}"))}));
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        let respondents: Vec<(String, Uuid)> = sqlx::query_as("SELECT input_request_id,respondent_id FROM intelligence_native_inputs WHERE conversation_id=$1 AND state='pending'")
            .bind(id).fetch_all(&state.pool).await?;
        for (request_id, request) in ask["inputRequests"].as_object().into_iter().flatten() {
            let Some((_, respondent)) = respondents.iter().find(|(key, _)| key == request_id)
            else {
                continue;
            };
            let group = if *respondent == actor {
                "mine"
            } else {
                "waitingOnOthers"
            };
            groups.get_mut(group).expect("known group").push(json!({
                "id":format!("{id}/{request_id}"),"kind":"question","state":"pending",
                "invocationId":id,"requestId":request_id,"title":request["prompt"],
                "prompt":request["prompt"],"options":request["options"],"allowFreeform":request["allowFreeform"],
                "waitingOn":[respondent],"readWith":call("read",format!("discovery/{id}")),
                "answerWith":call("update",format!("discovery/{id}/requests/{request_id}")),
            }));
        }
    }
    // Delivery questions use the same authorized thread read clients already have.
    let threads: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT w.thread_id FROM team_work w JOIN team_questions q ON q.thread_id=w.thread_id WHERE w.org_id=$1 AND w.project_id=$2 AND q.answer IS NULL ORDER BY w.thread_id")
        .bind(org).bind(project).fetch_all(&state.pool).await?;
    for thread in threads {
        let detail = match &viewer {
            Viewer::External(g) => crate::team_work::pending_questions(state, g, thread).await,
            Viewer::Native(c) => crate::team_work::pending_questions_native(state, c, thread).await,
        };
        let detail = match detail {
            Ok(detail) => detail,
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(error) => return Err(error),
        };
        for question in detail["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|q| q["answer"].is_null())
        {
            let group = if question["respondentId"] == json!(actor) {
                "mine"
            } else {
                "waitingOnOthers"
            };
            let id = question["id"].as_str().unwrap_or_default();
            groups.get_mut(group).expect("known group").push(json!({
                "id":id,"kind":"question","state":"pending","threadId":thread,"waitForAnswer":question["waitForAnswer"],
                "title":question["question"],"prompt":question["question"],"waitingOn":[question["respondentId"]],
                "readWith":call("read",format!("threads/{thread}")),
                "answerWith":call("update",format!("threads/{thread}/questions/{id}?key=<key>")),
            }));
        }
    }
    let members: Vec<(Uuid, String)> = sqlx::query_as("SELECT u.id,u.name FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 AND m.active")
        .bind(org).fetch_all(&state.pool).await?;
    for (name, items) in &mut groups {
        for item in items.iter_mut() {
            item["waitingOn"] = json!(
                item["waitingOn"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|id| {
                        let member = members.iter().find(|(member, _)| json!(member) == *id);
                        json!({"id":id,"name":member.map(|(_,name)| name)})
                    })
                    .collect::<Vec<_>>()
            );
        }
        items.sort_by(|a, b| {
            if *name == "recent" {
                b["at"]
                    .as_str()
                    .cmp(&a["at"].as_str())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            } else {
                a["id"].as_str().cmp(&b["id"].as_str())
            }
        });
    }
    if json!(crate::knowledge_files::head(state, project).await?) != revision {
        return Err(AppError::Conflict(
            "Knowledge changed during the overview read. Read decisions again.".into(),
        ));
    }
    let snapshot = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(
                &json!({"revision":revision,"groups":groups,"unavailable":unavailable})
            )
            .map_err(anyhow::Error::from)?
        )
    );
    if query
        .snapshot
        .as_ref()
        .is_some_and(|prior| prior != &snapshot)
    {
        return Err(AppError::Conflict(
            "Decisions changed while paging. Read decisions again for the current groups.".into(),
        ));
    }
    let mut result = json!({"knowledgeRevision":revision,"snapshot":snapshot,"observedAt":chrono::Utc::now(),"limit":limit,"complete":unavailable.is_empty(),"unavailable":unavailable,
        "guidance":"Group totals count readable recorded items. When a group is incomplete, an empty list means no readable items were found, not that nobody is waiting. Unavailable questions may be awaiting you or other people; preserve that uncertainty in the answer."});
    for (name, items) in groups {
        if query
            .group
            .as_deref()
            .is_some_and(|selected| selected != name)
        {
            continue;
        }
        let offset = if query.group.is_some() {
            query.offset
        } else {
            0
        };
        let next = offset.saturating_add(limit);
        result[name] = json!({"items":items.iter().skip(offset).take(limit).collect::<Vec<_>>(),"total":items.len(),"offset":offset,"complete":name == "recent" || unavailable.is_empty(),
            "nextRead":if next < items.len() { call("read",format!("decisions?group={name}&offset={next}&limit={limit}&snapshot={snapshot}")) } else { Value::Null }});
    }
    viewer.authorize(state).await?;
    Ok(result)
}

/// Only explicit links to scopes/features establish this association. A shared
/// keyword or a private routed question does not authorize a delivery summary.
struct LinkedDeliveriesCache {
    /// `(thread_id, scope_id)` ordered by `updated_at DESC, thread_id`.
    candidates: Vec<(Uuid, String)>,
    /// Cached authorized delivery summary per thread (`None` = forbidden/not found).
    threads: std::collections::HashMap<Uuid, Option<Value>>,
}

impl LinkedDeliveriesCache {
    fn item_scopes(item: &Value) -> Vec<String> {
        item["links"]["outgoing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|link| {
                matches!(link["document"]["type"].as_str(), Some(kind) if kind.eq_ignore_ascii_case("scope") || kind.eq_ignore_ascii_case("feature"))
            })
            .filter_map(|link| link["document"]["id"].as_str().map(str::to_owned))
            .collect()
    }

    async fn prefetch(
        state: &AppState,
        org: Uuid,
        project: Uuid,
        items: &[Value],
    ) -> AppResult<Self> {
        let all_scopes: Vec<String> = items
            .iter()
            .flat_map(Self::item_scopes)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if all_scopes.is_empty() {
            return Ok(Self {
                candidates: Vec::new(),
                threads: std::collections::HashMap::new(),
            });
        }
        let candidates: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT thread_id,scope_binding->'scope'->>'id' FROM team_work WHERE org_id=$1 AND project_id=$2 AND scope_binding->'scope'->>'id'=ANY($3) ORDER BY updated_at DESC,thread_id",
        )
        .bind(org)
        .bind(project)
        .bind(&all_scopes)
        .fetch_all(&state.pool)
        .await?;
        Ok(Self {
            candidates,
            threads: std::collections::HashMap::new(),
        })
    }

    async fn for_item(
        &mut self,
        state: &AppState,
        viewer: &Viewer<'_>,
        item: &Value,
    ) -> AppResult<Value> {
        let (actor, org, _) = viewer.ids()?;
        let scopes = Self::item_scopes(item);
        if scopes.is_empty() {
            return Ok(json!({"items":[],"complete":true,"association":"explicitScopeReference"}));
        }
        let matching: Vec<Uuid> = self
            .candidates
            .iter()
            .filter(|(_, scope_id)| scopes.iter().any(|s| s == scope_id))
            .map(|(thread_id, _)| *thread_id)
            .collect();
        let mut items = Vec::new();
        let mut complete = true;
        for thread in matching {
            if !self.threads.contains_key(&thread) {
                let permitted = match viewer {
                    Viewer::External(grant) => {
                        crate::team_work::pending_questions(state, grant, thread).await
                    }
                    Viewer::Native(context) => {
                        crate::team_work::pending_questions_native(state, context, thread).await
                    }
                };
                match permitted {
                    Ok(_) => {
                        let detail = crate::team_work::status(state, actor, org, thread).await?;
                        let results: Vec<Value> = detail["results"].as_array().into_iter().flatten().map(|result| {
                            json!({"id":result["fileId"],"revision":result["revision"],
                                "readWith":call("read",format!("knowledge/{}",result["fileId"].as_str().unwrap_or_default()))})
                        }).collect();
                        let validation: Vec<Value> = detail["validationRuns"].as_array().into_iter().flatten().map(|run| {
                            json!({"operationId":run["operationId"],"exitCode":run["exitCode"],"revisions":run["revisions"],"finishedAt":run["finishedAt"]})
                        }).collect();
                        self.threads.insert(
                            thread,
                            Some(json!({"threadId":thread,"state":detail["state"],
                                "progress":detail["progress"],"scopeId":detail["scopeBinding"]["scope"]["id"],
                                "results":results,"validationRuns":validation,
                                "readWith":call("read",format!("threads/{thread}")),
                                "mcpApp":{"tool":"show_thread","arguments":{"thread_id":thread}}})),
                        );
                    }
                    Err(AppError::Forbidden | AppError::NotFound) => {
                        self.threads.insert(thread, None);
                    }
                    Err(error) => return Err(error),
                }
            }
            let Some(summary) = self.threads.get(&thread).and_then(|v| v.as_ref()) else {
                continue;
            };
            if items.len() == 20 {
                complete = false;
                break;
            }
            items.push(summary.clone());
        }
        Ok(json!({"items":items,"complete":complete,"limit":20,
            "association":"explicitScopeReference",
            "guidance":"Current recorded delivery state for explicitly linked scopes. Completion does not resolve this choice or accept its working assumption. Progress is reported by Delivery and may predate current state; inspect the result and validation references for evidence. No readable delivery evidence is not proof that no work exists."}))
    }
}

async fn external_requests(state: &AppState, grant: &Grant, id: Uuid) -> AppResult<Value> {
    let creator: Uuid = sqlx::query_scalar("SELECT creator_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND project_id=$3 AND creation_operation LIKE 'mcp-invocation-%'")
        .bind(id).bind(grant.org_id).bind(grant.project_id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let requests = if grant.actor_id == creator {
        crate::intelligence::presentation::stored_channel_requests(state, grant.actor_id, id)
            .await?
    } else {
        crate::intelligence::presentation::stored_routed_requests(
            state,
            grant.actor_id,
            grant.project_id,
            id,
        )
        .await?
    };
    let requests: BTreeMap<String, Value> = requests
        .into_iter()
        .filter_map(|r| r["requestId"].as_str().map(|id| (id.to_owned(), r.clone())))
        .collect();
    Ok(json!({"inputRequests":requests}))
}

/// Intersect the question-only view for every member of the receiving conversation.
/// A private route grants access to its question, never to the source conversation.
async fn native_requests(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    let creator: Uuid = sqlx::query_scalar("SELECT creator_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND project_id=$3 AND creation_operation LIKE 'mcp-invocation-%'")
        .bind(id).bind(context.organization_id).bind(project).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let mut visible: Option<BTreeMap<String, Value>> = None;
    for actor in std::iter::once(&context.actor_id).chain(context.audience.iter()) {
        let requests = if *actor == creator {
            crate::intelligence::presentation::stored_channel_requests(state, *actor, id).await?
        } else {
            crate::intelligence::presentation::stored_routed_requests(state, *actor, project, id)
                .await?
        };
        let current: BTreeMap<String, Value> = requests
            .into_iter()
            .filter_map(|r| r["requestId"].as_str().map(|id| (id.to_owned(), r.clone())))
            .collect();
        match &mut visible {
            None => visible = Some(current),
            Some(visible) => visible.retain(|id, _| current.contains_key(id)),
        }
    }
    Ok(json!({"inputRequests":visible.unwrap_or_default()}))
}
