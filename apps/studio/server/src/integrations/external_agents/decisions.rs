//! A direct, authorization-preserving overview of choices and requests for input.
use super::*;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::BTreeMap;

mod compact;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    group: Option<String>,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
    snapshot: Option<String>,
    /// `summary` (one line per item) or `full`; omitted, a sandbox agent reads the summary.
    detail: Option<String>,
    /// Words every returned item contains in its title, path, prompt or body.
    q: Option<String>,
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
    let Some(_) = context.conversation_id else {
        return overview(state, Viewer::Native(context), args).await;
    };
    let allowed = crate::intelligence::projects::AllowedProjects::load(state, context).await?;
    match allowed.projects() {
        [] => overview(state, Viewer::Native(context), args).await,
        [only] => {
            // Slack callbacks bind authz to the conversation home. Enter the allowed
            // project through `state_for` so a non-home read is not refused.
            let scoped_state = allowed.state_for(state, only.id)?;
            let scoped = allowed.context_for(context, only.id)?;
            overview(&scoped_state, Viewer::Native(&scoped), args).await
        }
        _ => span_readable_projects(state, context, &allowed, args).await,
    }
}

/// Outstanding decisions across every project this conversation may read, under the same
/// audience rules as `projects.search`.
async fn span_readable_projects(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    allowed: &crate::intelligence::projects::AllowedProjects,
    args: &Value,
) -> AppResult<Value> {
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
    let detail = compact::Detail::resolve(query.detail.as_deref(), true)
        .ok_or_else(|| AppError::Invalid("Use detail summary or full.".into()))?;
    let limit = query.limit.unwrap_or(detail.default_limit()).clamp(1, 100);
    let collect = json!({
        "detail": query.detail.clone().unwrap_or_else(|| "summary".into()),
        "q": query.q,
        "limit": 100,
    });
    let mut groups: BTreeMap<&str, Vec<Value>> =
        names.into_iter().map(|name| (name, vec![])).collect();
    let mut unavailable = Vec::new();
    for project in allowed.projects() {
        // Each project needs its own `within_project` state. Reusing the home-bound
        // Slack callback state makes `authz.check` refuse every non-home read.
        let proj_state = allowed.state_for(state, project.id)?;
        let proj_ctx = allowed.context_for(context, project.id)?;
        let page = overview(&proj_state, Viewer::Native(&proj_ctx), &collect).await?;
        for name in names {
            if let Some(items) = page[name]["items"].as_array() {
                groups
                    .get_mut(name)
                    .expect("known group")
                    .extend(items.iter().cloned().map(|mut item| {
                        item["project"] = json!(project.name);
                        item
                    }));
            }
        }
        if let Some(items) = page["unavailable"].as_array() {
            unavailable.extend(items.iter().cloned());
        }
    }
    for (name, items) in &mut groups {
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
    let snapshot = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&json!({"groups": groups, "unavailable": unavailable}))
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
    let mut result = json!({
        "projectIds": allowed.projects().iter().map(|p| p.id).collect::<Vec<_>>(),
        "snapshot": snapshot,
        "observedAt": chrono::Utc::now(),
        "limit": limit,
        "complete": unavailable.is_empty(),
        "unavailable": unavailable,
        "detail": "summary",
        "guidance": compact::GUIDANCE,
    });
    if detail == compact::Detail::Full {
        result["detail"] = json!("full");
    }
    let also: String = [
        ("detail", query.detail.as_deref()),
        ("q", query.q.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some(format!("&{name}={}", compact::encode(value?))))
    .collect();
    for name in names {
        if query
            .group
            .as_deref()
            .is_some_and(|selected| selected != name)
        {
            continue;
        }
        let items = groups.get(name).cloned().unwrap_or_default();
        let offset = if query.group.is_some() {
            query.offset
        } else {
            0
        };
        let total = items.len();
        let page_items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
        let next = offset.saturating_add(limit);
        result[name] = json!({
            "items": page_items,
            "total": total,
            "offset": offset,
            "complete": name == "recent" || unavailable.is_empty(),
            "nextRead": if next < total {
                call("read", format!("decisions?group={name}&offset={next}&limit={limit}&snapshot={snapshot}{also}"))
            } else {
                Value::Null
            }
        });
    }
    Ok(result)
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
                crate::intelligence::knowledge::guard_read(state, &mut tx, c, project, true)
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
    let detail =
        compact::Detail::resolve(query.detail.as_deref(), matches!(viewer, Viewer::Native(_)))
            .ok_or_else(|| AppError::Invalid("Use detail summary or full.".into()))?;
    let words = compact::words(query.q.as_deref());
    // A filter with no word to match would return everything as if it had matched.
    if query.q.is_some() && words.is_empty() {
        return Err(AppError::Invalid(
            "Give q at least one word of two or more letters or digits.".into(),
        ));
    }
    if query.group.as_deref().is_some_and(|g| !names.contains(&g))
        || (query.offset > 0 && (query.group.is_none() || query.snapshot.is_none()))
    {
        return Err(AppError::Invalid(
            "Use a returned nextRead to continue a decision group.".into(),
        ));
    }
    viewer.authorize(state).await?;
    let limit = query.limit.unwrap_or(detail.default_limit()).clamp(1, 100);
    let mut groups: BTreeMap<&str, Vec<Value>> =
        names.into_iter().map(|name| (name, vec![])).collect();
    let knowledge = match &viewer {
        Viewer::External(g) => crate::knowledge_files::decision_items::read(state, g).await?,
        Viewer::Native(c) => crate::knowledge_files::decision_items::read_native(state, c).await?,
    };
    let revision = json!(knowledge.revision);
    let knowledge_graph = knowledge.graph;
    for mut item in knowledge.items {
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
    let candidate_ids: Vec<Uuid> = candidates.iter().map(|c| c.get("id")).collect();
    let mut respondents_by_conversation: std::collections::HashMap<Uuid, Vec<(String, Uuid)>> =
        std::collections::HashMap::new();
    if !candidate_ids.is_empty() {
        let rows: Vec<(Uuid, String, Uuid)> = sqlx::query_as(
            "SELECT conversation_id,input_request_id,respondent_id FROM intelligence_native_inputs WHERE conversation_id=ANY($1) AND state='pending'",
        )
        .bind(&candidate_ids)
        .fetch_all(&state.pool)
        .await?;
        for (conversation_id, input_request_id, respondent_id) in rows {
            respondents_by_conversation
                .entry(conversation_id)
                .or_default()
                .push((input_request_id, respondent_id));
        }
    }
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
        let respondents = respondents_by_conversation
            .get(&id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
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
    // Delivery questions use the same authorized thread read clients already have, batched.
    let threads: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT w.thread_id FROM team_work w JOIN team_questions q ON q.thread_id=w.thread_id WHERE w.org_id=$1 AND w.project_id=$2 AND q.answer IS NULL ORDER BY w.thread_id")
        .bind(org).bind(project).fetch_all(&state.pool).await?;
    let questions_by_thread = match &viewer {
        Viewer::External(g) => {
            crate::team_work::pending_questions_batch(state, g, &threads).await?
        }
        Viewer::Native(c) => {
            crate::team_work::pending_questions_native_batch(state, c, &threads).await?
        }
    };
    for (thread, questions) in questions_by_thread {
        for question in questions.into_iter().filter(|q| q["answer"].is_null()) {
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
        let body = |item: &Value| -> Option<&str> {
            let id = item["id"].as_str()?.parse::<Uuid>().ok()?;
            Some(knowledge_graph.as_deref()?.nodes.get(&id)?.content.as_str())
        };
        items.retain(|item| {
            (detail == compact::Detail::Full || *name != "recent" || compact::recent_choice(item))
                && (words.is_empty() || compact::matches(item, body(item), &words))
        });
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
        for item in items.iter_mut() {
            item["projectId"] = json!(project);
        }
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
    // Slice the requested group(s) first, then hydrate content and deliveryContext only on the
    // returned page items so off-page items avoid 16 KB string allocations and delivery lookups.
    let mut paged: Vec<(&str, usize, usize, Vec<Value>)> = Vec::new();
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
        let total = items.len();
        let page_items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
        paged.push((name, total, offset, page_items));
    }
    let mut delivery_cache = LinkedDeliveriesCache::prefetch(
        state,
        org,
        project,
        paged
            .iter()
            .flat_map(|(_, _, _, items)| items.iter())
            .filter(|item| detail == compact::Detail::Full && item["kind"] != "question"),
    )
    .await?;
    let mut result = json!({"knowledgeRevision":revision,"snapshot":snapshot,"observedAt":chrono::Utc::now(),"limit":limit,"complete":unavailable.is_empty(),"unavailable":unavailable,
        "guidance":"Group totals count readable recorded items. When a group is incomplete, an empty list means no readable items were found, not that nobody is waiting. Unavailable questions may be awaiting you or other people; preserve that uncertainty in the answer."});
    if detail == compact::Detail::Summary {
        result["detail"] = json!("summary");
        result["guidance"] = json!(compact::GUIDANCE);
    }
    // The next page reads the same selection, so it carries the same detail and filter.
    let also: String = [
        ("detail", query.detail.as_deref()),
        ("q", query.q.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some(format!("&{name}={}", compact::encode(value?))))
    .collect();
    for (name, total, offset, mut page_items) in paged {
        for item in &mut page_items {
            if detail == compact::Detail::Summary {
                let choice = item["id"]
                    .as_str()
                    .and_then(|id| id.parse::<Uuid>().ok())
                    .zip(knowledge_graph.as_deref())
                    .map(|(id, graph)| graph.snippet(id, ""));
                *item = compact::row(item, choice);
            } else if item["kind"] != "question" {
                crate::knowledge_files::decision_items::hydrate_content(
                    item,
                    knowledge_graph.as_deref(),
                );
                item["deliveryContext"] = delivery_cache.for_item(state, &viewer, item).await?;
            }
        }
        let next = offset.saturating_add(limit);
        result[name] = json!({"items":page_items,"total":total,"offset":offset,"complete":name == "recent" || unavailable.is_empty(),
            "nextRead":if next < total { call("read",format!("decisions?group={name}&offset={next}&limit={limit}&snapshot={snapshot}{also}")) } else { Value::Null }});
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

    async fn prefetch<'a>(
        state: &AppState,
        org: Uuid,
        project: Uuid,
        items: impl Iterator<Item = &'a Value>,
    ) -> AppResult<Self> {
        let all_scopes: Vec<String> = items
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
            if let std::collections::hash_map::Entry::Vacant(e) = self.threads.entry(thread) {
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
                        e.insert(Some(json!({"threadId":thread,"state":detail["state"],
                                "progress":detail["progress"],"scopeId":detail["scopeBinding"]["scope"]["id"],
                                "results":results,"validationRuns":validation,
                                "readWith":call("read",format!("threads/{thread}")),
                                "mcpApp":{"tool":"show_thread","arguments":{"thread_id":thread}}})));
                    }
                    Err(AppError::Forbidden | AppError::NotFound) => {
                        e.insert(None);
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

#[cfg(test)]
mod wave1c_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_wave1c_decisions_snapshot_pagination_delivery_context_and_private_questions()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("wave1c_decisions", |pool| async move {
            let _identity = crate::identity_fixture::Fixture::start().await?;
            let state = crate::workspace::join_smoke::state(pool.clone()).await?;
            let (alice, bob, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Alice'),($2,'Bob')")
                .bind(alice)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(bob)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Core','core')")
                .bind(project)
                .bind(org)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project)
                .bind(org)
                .bind(alice)
                .execute(&mut *tx)
                .await?;

            // Create live grants in agent_connections so active_grant succeeds.
            let alice_grant_id = Uuid::new_v4();
            let bob_grant_id = Uuid::new_v4();
            for (gid, uid) in [(alice_grant_id, alice), (bob_grant_id, bob)] {
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'test','Test',$5,now()+interval '1 day')")
                    .bind(gid)
                    .bind(uid)
                    .bind(org)
                    .bind(project)
                    .bind(gid.to_string())
                    .execute(&mut *tx)
                    .await?;
            }
            // Create a scope document + a linked delivery thread, plus a private thread with a pending question.
            let scope_id = Uuid::new_v4();
            let public_thread = Uuid::new_v4();
            let private_thread = Uuid::new_v4();
            let public_question = Uuid::new_v4();
            let private_question = Uuid::new_v4();
            for (tid, private, title, qid, qtext, binding) in [
                (
                    public_thread,
                    false,
                    "Public delivery thread",
                    public_question,
                    "Public question for Bob?",
                    Some(json!({"scope": {"id": scope_id.to_string(), "title": "Wave 1C Scope"}})),
                ),
                (
                    private_thread,
                    true,
                    "Alice private thread",
                    private_question,
                    "Alice secret question?",
                    None,
                ),
            ] {
                let conv_id = Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                    .bind(conv_id)
                    .bind(org)
                    .bind(project)
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,'system-agent')")
                    .bind(conv_id)
                    .bind(org)
                    .bind(project)
                    .bind(alice)
                    .bind(format!("wave1c-dec-conv-{tid}"))
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',$4,$5)")
                    .bind(tid)
                    .bind(org)
                    .bind(project)
                    .bind(private)
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
                state.authz.grant_owner_in_tx(&mut tx, org, tid, alice).await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$2)")
                    .bind(tid)
                    .bind(title)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')")
                    .bind(tid)
                    .bind(alice)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,scope_binding,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,'sha','running',$8,now())")
                    .bind(tid)
                    .bind(org)
                    .bind(project)
                    .bind(conv_id)
                    .bind(alice)
                    .bind(alice_grant_id)
                    .bind(format!("start-{tid}"))
                    .bind(binding)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,wait_for_answer) VALUES($1,$2,$3,$4,$5,true)")
                    .bind(qid)
                    .bind(tid)
                    .bind(format!("q-{qid}"))
                    .bind(qtext)
                    .bind(bob)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;

            // Configure S3 env vars once so Storage::configured() hits our seeded in-memory READ cache.
            // SAFETY: single-threaded env setup for this isolated PG test.
            unsafe {
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", "http://127.0.0.1:1");
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "wave1c-decisions-test");
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "test");
                std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "test");
            }
            let storage = crate::knowledge_files::Storage::configured()?;
            let dec_a = Uuid::new_v4();
            let dec_b = Uuid::new_v4();
            let dec_accepted = Uuid::new_v4();
            let dec_rejected = Uuid::new_v4();
            let rev_id = Uuid::new_v4();
            let long_body = "x".repeat(16500);
            let scope_body = "---\ntype: scope\ntitle: Wave 1C Scope\nsupabuild:\n  status: accepted\n---\nScope text.\n";
            let dec_a_body = format!(
                "---\ntype: decision\ntitle: Decision A with delivery\nsupabuild:\n  status: proposed\n  links:\n  - rel: references\n    target: {scope_id}\n---\n{long_body}\n"
            );
            let dec_b_body = "---\ntype: decision\ntitle: Decision B second page\nsupabuild:\n  status: proposed\n---\nShort body.\n";
            let scope_ref = storage.seed_in_memory("scopes/wave1c.md", scope_body.as_bytes().to_vec());
            let dec_a_ref = storage.seed_in_memory("decisions/a.md", dec_a_body.as_bytes().to_vec());
            let dec_b_ref = storage.seed_in_memory("decisions/b.md", dec_b_body.as_bytes().to_vec());
            let accepted_ref = storage.seed_in_memory(
                "decisions/accepted.md",
                b"---\ntype: decision\ntitle: Accepted choice\nsupabuild:\n  status: accepted\n---\nWe chose this.\n".to_vec(),
            );
            let rejected_ref = storage.seed_in_memory(
                "decisions/rejected.md",
                b"---\ntype: decision\ntitle: Rejected choice\nsupabuild:\n  status: rejected\n---\nWe did not choose this.\n".to_vec(),
            );
            let manifest = json!({
                "schema_version": 1,
                "project_id": project,
                "revision": rev_id,
                "parent_revision": null,
                "files": [
                    {"id": scope_id, "path": "scopes/wave1c.md", "object": scope_ref},
                    {"id": dec_a, "path": "decisions/a.md", "object": dec_a_ref},
                    {"id": dec_b, "path": "decisions/b.md", "object": dec_b_ref},
                    {"id": dec_accepted, "path": "decisions/accepted.md", "object": accepted_ref},
                    {"id": dec_rejected, "path": "decisions/rejected.md", "object": rejected_ref}
                ]
            });
            let manifest_ref = storage.seed_in_memory("manifest-decisions.json", serde_json::to_vec(&manifest)?);
            sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref,created_at) VALUES($1,$2,$3,'dec-seed-1','sha',$4,now())")
                .bind(project)
                .bind(rev_id)
                .bind(alice)
                .bind(json!(manifest_ref))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO knowledge_file_heads(project_id,revision) VALUES($1,$2)")
                .bind(project)
                .bind(rev_id)
                .execute(&pool)
                .await?;

            let alice_grant = Grant {
                id: alice_grant_id,
                actor_id: alice,
                org_id: org,
                project_id: project,
                client_id: "test".into(),
            };
            let bob_grant = Grant {
                id: bob_grant_id,
                actor_id: bob,
                org_id: org,
                project_id: project,
                client_id: "test".into(),
            };

            // Page 1 -> follow nextRead -> Page 2 with exact same snapshot!
            let page1 = read(&state, &alice_grant, &json!({"group": "mine", "limit": 1})).await?;
            let snap1 = page1["snapshot"].as_str().expect("snapshot").to_owned();
            assert_eq!(page1["mine"]["items"].as_array().unwrap().len(), 1);
            assert!(page1["mine"]["total"].as_u64().unwrap() >= 2);
            let next_path = page1["mine"]["nextRead"]["arguments"]["path"]
                .as_str()
                .expect("nextRead path");
            assert!(next_path.contains(&snap1), "{next_path}");

            let page2 = read(
                &state,
                &alice_grant,
                &json!({"group": "mine", "offset": 1, "limit": 1, "snapshot": snap1}),
            )
            .await?;
            assert_eq!(page2["snapshot"].as_str(), Some(snap1.as_str()));
            assert_eq!(page2["mine"]["items"].as_array().unwrap().len(), 1);

            // Verify hydrated content, contentTruncated, and deliveryContext across the two pages.
            let both: Vec<&Value> = page1["mine"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .chain(page2["mine"]["items"].as_array().unwrap().iter())
                .collect();
            let item_a = both
                .iter()
                .find(|i| i["id"] == json!(dec_a))
                .expect("dec_a on one of the two pages");
            assert_eq!(item_a["contentTruncated"], json!(true));
            assert_eq!(item_a["content"].as_str().unwrap().chars().count(), 16000);
            assert_eq!(
                item_a["deliveryContext"]["items"][0]["threadId"],
                json!(public_thread),
                "{item_a}"
            );

            // The summary a sandbox agent reads by default: one line per item, no bodies or
            // delivery context, and a word filter that carries into the next page.
            let summary = read(&state, &alice_grant, &json!({"detail": "summary"})).await?;
            assert_eq!(summary["detail"], "summary");
            let rows = summary["mine"]["items"].as_array().unwrap();
            let row_b = rows.iter().find(|i| i["id"] == json!(dec_b)).expect("{summary}");
            assert_eq!(row_b["choice"], "Short body.");
            assert_eq!(row_b["path"], "decisions/b.md");
            assert!(rows.iter().all(|i| i.get("content").is_none()
                && i.get("deliveryContext").is_none() && i.get("links").is_none()));
            let full = read(&state, &alice_grant, &json!({})).await?;
            assert!(summary.to_string().len() * 4 < full.to_string().len());
            let filtered = read(
                &state,
                &alice_grant,
                &json!({"detail": "summary", "q": "second page", "group": "mine", "limit": 1}),
            )
            .await?;
            let only: Vec<_> = filtered["mine"]["items"].as_array().unwrap().iter().map(|i| &i["id"]).collect();
            assert_eq!(only, vec![&json!(dec_b)], "{filtered}");
            assert_eq!(filtered["mine"]["total"], 1);
            assert!(read(&state, &alice_grant, &json!({"detail": "all"})).await.is_err());
            // A filter with no usable word is refused, not read as no filter.
            assert!(matches!(
                read(&state, &alice_grant, &json!({"detail": "summary", "q": "a ?"})).await,
                Err(AppError::Invalid(_))
            ));

            // The summary's recent group holds accepted decisions only; the full one keeps
            // the rejected choice too.
            let recent_ids = |view: &Value| -> Vec<Value> {
                view["recent"]["items"].as_array().unwrap().iter().map(|i| i["id"].clone()).collect()
            };
            let summary_recent = recent_ids(&summary);
            assert!(summary_recent.contains(&json!(dec_accepted)), "{summary}");
            assert!(!summary_recent.contains(&json!(dec_rejected)), "{summary}");
            let full_recent = recent_ids(&full);
            assert!(full_recent.contains(&json!(dec_accepted)) && full_recent.contains(&json!(dec_rejected)), "{full}");
            assert!(summary["recent"]["total"].as_u64() < full["recent"]["total"].as_u64());

            // Two-viewer private thread isolation on batched team_questions (external + native).
            let bob_view = read(&state, &bob_grant, &json!({})).await?;
            let bob_text = bob_view.to_string();
            assert!(bob_text.contains(&public_question.to_string()), "{bob_view}");
            assert!(!bob_text.contains(&private_question.to_string()), "private question leaked: {bob_view}");

            let policy_revision: i64 =
                sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
                    .bind(org)
                    .fetch_one(&pool)
                    .await?;
            let native_ctx = crate::intelligence::ExecutionContext {
                actor_id: alice,
                initiating_actor_id: alice,
                organization_id: org,
                project_id: Some(project),
                resource_id: None,
                conversation_id: None,
                audience: vec![alice, bob],
                policy_revision,
                external_grant_id: None,
                capabilities: Vec::new(),
            };
            let native_qs = crate::team_work::pending_questions_native_batch(
                &state,
                &native_ctx,
                &[public_thread, private_thread],
            )
            .await?;
            assert!(native_qs.contains_key(&public_thread));
            assert!(
                !native_qs.contains_key(&private_thread),
                "native audience intersection must hide private thread"
            );
            Ok(())
        })
        .await
    }
}
