//! A build is an explicit, member-authorized consequence of one proposal acceptance.
//! The thread comes from the document, never from a client-selected destination.
use super::*;
use crate::{team_work, thread_conversation as conversation};

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Destination {
    Cloud,
    Local,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    pub thread_id: Uuid,
    pub destination: Destination,
}

pub(crate) const DISCONNECTED: &str =
    "No local agent is connected. Connect an agent in Settings to build locally.";

// Only an active agent connection listening for this project's thread activity.
// Prefer the member's own session on this thread. A generic notification webhook
// or a chat account is not an agent that can take a build.
pub(crate) async fn receiver<'e, E>(
    executor: E,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
) -> AppResult<Option<String>>
where
    E: sqlx::PgExecutor<'e>,
{
    lookup(executor, actor, org, project, thread, false).await
}

/// `receiver`, or else one whose last delivery failed. Only for a caller that delivers to it
/// at once and tells the member the outcome, so a retry after the agent came back can reach it.
pub(crate) async fn receiver_or_failing<'e, E>(
    executor: E,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
) -> AppResult<Option<String>>
where
    E: sqlx::PgExecutor<'e>,
{
    lookup(executor, actor, org, project, thread, true).await
}

async fn lookup<'e, E>(
    executor: E,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
    failing: bool,
) -> AppResult<Option<String>>
where
    E: sqlx::PgExecutor<'e>,
{
    Ok(sqlx::query_scalar(
        "SELECT s.id FROM agent_connections c
         JOIN mcp_event_subscriptions s ON s.grant_id=c.id
         JOIN projects p ON p.id=$3 AND p.org_id=c.org_id AND p.archived_at IS NULL
         WHERE c.actor_id=$1 AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now()
           AND c.token_hash IS NOT NULL AND EXISTS(SELECT 1 FROM projects home WHERE home.id=c.project_id AND home.archived_at IS NULL)
           AND c.client_id NOT IN ('slack','incident-handoff','studio-web','webhook')
           AND (c.project_id=p.id OR EXISTS (SELECT 1 FROM agent_connection_projects x WHERE x.connection_id=c.id AND x.project_id=p.id))
           AND s.event='thread.activity' AND s.origin IN ('client','studio')
           AND (s.expires_at IS NULL OR s.expires_at>now()) AND ($5 OR s.last_delivery_error IS NULL)
           AND (s.arguments->>'threadId' IS NULL OR s.arguments->>'threadId'=$4::uuid::text)
           AND (s.arguments->>'project'=p.id::text OR (s.arguments->>'project' IS NULL AND (s.arguments->>'threadId' IS NULL OR c.project_id=p.id)))
           AND NOT EXISTS (SELECT 1 FROM member_notification_profiles n WHERE n.org_id=c.org_id AND n.member_id=c.actor_id AND n.target=c.id::text AND n.profile='none')
         ORDER BY s.last_delivery_error IS NOT NULL,(SELECT max(j.id) FROM audit_events j WHERE j.org_id=$2 AND j.resource_id=$4 AND j.actor_id=$1 AND j.action='local_session' AND j.data->>'connection'=c.id::text) DESC NULLS LAST,
                  c.last_used_at DESC NULLS LAST,s.last_delivery_at DESC NULLS LAST,s.created_at DESC,s.id LIMIT 1")
        .bind(actor).bind(org).bind(project).bind(thread).bind(failing).fetch_optional(executor).await?)
}

pub(crate) async fn choices(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Value> {
    // Execute is the permission to spend on work. The normal delivery path still
    // owns capacity, model limits and billing.
    let rights = state
        .authz
        .permissions(actor, org, project, &["approve", "edit", "execute"])
        .await?;
    if !rights.allows("approve") || !rights.allows("edit") || !rights.allows("execute") {
        return Ok(Value::Null);
    }
    let access = state
        .authz
        .permissions(actor, org, thread, &["execute", "comment"])
        .await?;
    if !access.allows("execute") || !access.allows("comment") {
        return Ok(Value::Null);
    }
    let local = receiver(&state.pool, actor, org, project, Some(thread))
        .await?
        .is_some();
    Ok(json!({"threadId":thread,"local":local}))
}

pub(crate) async fn accept(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    input: acceptance::Decide,
    channel: acceptance::Channel,
    build: Request,
) -> AppResult<Value> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    let file = input.file_id;
    let (action, rationale) = (input.action.clone(), input.rationale.clone());
    let thread = build.thread_id;
    if input.action != "accept" {
        return Err(invalid("Only accepting a proposal can start a build."));
    }
    team_work::in_project(state, grant, thread).await?;
    let Some((origin, title)) =
        conversation::document_thread_summary(state, actor, org, file).await?
    else {
        return Err(invalid(
            "This proposal has no thread. Open it in Studio to review it.",
        ));
    };
    if thread != origin {
        return Err(invalid(
            "The proposal’s thread changed. Open it again before building.",
        ));
    }
    let graph = retrieval::graph_at(
        state,
        &Authority::from(grant),
        Some(input.revision),
        &Storage::configured()?,
    )
    .await?;
    if graph.standing(file) != "proposed" {
        return Err(invalid("Only a pending proposal can start a build."));
    }
    let accepted = acceptance::revision_target(&graph, file).unwrap_or(file);
    let mut tx = state.pool.begin().await?;
    for (resource, right) in [
        (project, "execute"),
        (project, "edit"),
        (thread, "execute"),
        (thread, "comment"),
    ] {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, resource, right)
            .await?;
    }
    let local = if build.destination == Destination::Local {
        Some(
            receiver(&mut *tx, actor, org, project, Some(thread))
                .await?
                .ok_or_else(|| invalid(DISCONNECTED))?,
        )
    } else {
        None
    };
    // decide_tx serializes concurrent decisions, checks approve and verifies the
    // reviewed bytes. Neither a replay nor an unchanged standing starts work.
    let mut result = acceptance::decide_tx(
        state,
        &mut tx,
        actor,
        org,
        project,
        Some(thread),
        operation,
        input,
        channel,
    )
    .await?;
    if result["replayed"] == true || result["unchanged"] == true {
        return Ok(result);
    }
    let revision: Uuid =
        serde_json::from_value(result["revision"].clone()).map_err(anyhow::Error::from)?;
    let key = format!("decision-build:{revision}");
    let brief = "Implement the decision I just accepted on this thread. Verify the result and raise the change here.";
    if let Some(subscription) = local {
        // Only server-authored text is an instruction. The proposal itself stays
        // in Knowledge under its normal read policy.
        conversation::record(
            &mut tx,
            conversation::Entry {
                org,
                project: Some(project),
                thread: Some(thread),
                actor: Some(actor),
                kind: "comment",
                subject: None,
                addressed: Vec::new(),
                body: Some(brief),
                data: json!({"via":"decision","forAgent":true,"buildReceiver":subscription,
                    "documentId":accepted,"revision":revision}),
                operation: key.clone(),
            },
        )
        .await?;
        result["buildStatus"] = json!("Build queued for your local agent.");
    }
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(&state.pool, "knowledge", file).await;
    crate::chat::alignment::on_proposal_decided(
        &state.pool,
        org,
        project,
        file,
        Some(actor),
        &action,
        &rationale,
    )
    .await;
    if build.destination == Destination::Cloud {
        let scoped = AppState {
            authz: std::sync::Arc::new(state.authz.within_project(org, project, grant.id)),
            ..state.clone()
        };
        // Sandbox knowledge reads take a path in the thread snapshot, not a
        // document id or a project revision. Keep the path quoted as data.
        let path = json!(graph.nodes[&accepted].path);
        let brief =
            format!("{brief} Read the accepted decision in the knowledge snapshot at path {path}.");
        let outcome =
            team_work::start_in_thread(&scoped, grant, thread, &key, &title, &brief, None).await;
        result["buildStatus"] = json!(match outcome {
            Ok(team_work::ThreadStart::Started) => "Cloud delivery queued on this thread.",
            Ok(team_work::ThreadStart::AlreadyHasWork) =>
                "This thread already has a delivery. No second build started.",
            Ok(team_work::ThreadStart::MemberLacks(_)) =>
                "Cloud delivery needs permission. Ask a project admin for access.",
            Err(error) => {
                tracing::warn!(%thread, %error, "cloud delivery after decision not confirmed");
                "Cloud delivery could not be confirmed. Check the thread before starting again."
            }
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_receiver_handles_some_thread_and_none_thread_filtering() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("build_receiver_opt_thread", |pool| async move {
            let org = Uuid::new_v4();
            let project = Uuid::new_v4();
            let actor = Uuid::new_v4();
            let thread_a = Uuid::new_v4();
            let thread_b = Uuid::new_v4();
            let conn_pinned = Uuid::new_v4();
            let conn_unpinned = Uuid::new_v4();

            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Org','org')")
                .bind(org)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO users(id,email,name) VALUES($1,'a@example.com','Ana')")
                .bind(actor)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Proj','proj')")
                .bind(project)
                .bind(org)
                .execute(&pool)
                .await?;

            for (idx, (conn_id, last_used_offset)) in
                [(conn_pinned, "1 second"), (conn_unpinned, "10 seconds")]
                    .into_iter()
                    .enumerate()
            {
                sqlx::query(&format!(
                    "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at,last_used_at)
                     VALUES($1,$2,$3,$4,'codex','Local agent',$5,now() + interval '1 day', now() - interval '{last_used_offset}')"
                ))
                .bind(conn_id)
                .bind(org)
                .bind(project)
                .bind(actor)
                .bind(format!("hash-{idx}"))
                .execute(&pool)
                .await?;
            }

            // Pinned subscription on thread_a (newer last_used_at).
            sqlx::query(
                "INSERT INTO mcp_event_subscriptions(id,grant_id,event,origin,arguments,url,secret)
                 VALUES('sub_00000000000000000000000000000a01',$1,'thread.activity','client',$2,'https://example.com/hook','whsec_1')",
            )
            .bind(conn_pinned)
            .bind(json!({"project": project.to_string(), "threadId": thread_a.to_string()}))
            .execute(&pool)
            .await?;

            // Unpinned project-wide subscription (older last_used_at).
            sqlx::query(
                "INSERT INTO mcp_event_subscriptions(id,grant_id,event,origin,arguments,url,secret)
                 VALUES('sub_00000000000000000000000000000a02',$1,'thread.activity','client',$2,'https://example.com/hook','whsec_2')",
            )
            .bind(conn_unpinned)
            .bind(json!({"project": project.to_string()}))
            .execute(&pool)
            .await?;

            // Some(thread_a): matches pinned subscription (newer last_used_at).
            assert_eq!(
                receiver(&pool, actor, org, project, Some(thread_a)).await?.as_deref(),
                Some("sub_00000000000000000000000000000a01")
            );
            // Some(thread_b): pinned to thread_a does NOT match, falls back to unpinned.
            assert_eq!(
                receiver(&pool, actor, org, project, Some(thread_b)).await?.as_deref(),
                Some("sub_00000000000000000000000000000a02")
            );
            // None: excludes thread-pinned subscriptions, matches only unpinned.
            let mut tx = pool.begin().await?;
            assert_eq!(
                receiver(&mut *tx, actor, org, project, None).await?.as_deref(),
                Some("sub_00000000000000000000000000000a02")
            );
            tx.rollback().await?;

            // Remove unpinned subscription: None now returns None even though thread_a pinned exists.
            sqlx::query("DELETE FROM mcp_event_subscriptions WHERE id='sub_00000000000000000000000000000a02'")
                .execute(&pool)
                .await?;
            assert_eq!(receiver(&pool, actor, org, project, None).await?, None);
            assert_eq!(
                receiver(&pool, actor, org, project, Some(thread_a)).await?.as_deref(),
                Some("sub_00000000000000000000000000000a01")
            );

            // A failed last delivery: not live for a build, but a prototype send may retry it.
            sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error='HTTP 500' WHERE id='sub_00000000000000000000000000000a01'")
                .execute(&pool)
                .await?;
            assert_eq!(receiver(&pool, actor, org, project, Some(thread_a)).await?, None);
            assert_eq!(
                receiver_or_failing(&pool, actor, org, project, Some(thread_a))
                    .await?
                    .as_deref(),
                Some("sub_00000000000000000000000000000a01")
            );
            Ok(())
        })
        .await
    }

    /// Accepting a proposal with a build settles its shared Slack card, as a plain accept does:
    /// the card stops offering Accept and Reject. A card not sent yet is closed unsent. A card
    /// someone is answering right now, and another proposal's card, are left alone.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
    async fn postgres_accept_and_build_settles_the_shared_slack_card() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests::{decider_and_editor, knowledge, propose, state_for};
        studio_db::test_util::isolated("build_settles_card", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let (decider, _) = decider_and_editor(&state).await?;
            sqlx::query(
                "INSERT INTO mcp_event_subscriptions(id,grant_id,event,origin,arguments,url,secret)
                 VALUES('sub_00000000000000000000000000000b01',$1,'thread.activity','client',$2,'https://example.com/hook','whsec_1')",
            )
            .bind(decider.id)
            .bind(json!({"project": decider.project_id.to_string()}))
            .execute(&pool)
            .await?;
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,token_reference) VALUES($1,$2,'slack','T1','Team','UBOT','token')")
                .bind(install)
                .bind(decider.org_id)
                .execute(&pool)
                .await?;
            let card = async |document: Uuid, sent: Option<&str>, detail: Value| {
                sqlx::query("INSERT INTO slack_alignment_cards(id,install_id,project_id,document_id,asked_revision,channel_id,message_ts,detail) VALUES($1,$2,$3,$4,$5,'C1',$6,$7)")
                    .bind(Uuid::new_v4()).bind(install).bind(decider.project_id).bind(document).bind(Uuid::new_v4()).bind(sent).bind(detail)
                    .execute(&pool).await
            };
            let shown = async |document: Uuid| -> sqlx::Result<(String, Option<String>)> {
                sqlx::query_as(
                    "SELECT state,detail->'outcome'->>'answer' FROM slack_alignment_cards WHERE document_id=$1",
                )
                .bind(document)
                .fetch_one(&pool)
                .await
            };
            let other = propose(&state, &decider, "other-card", "other-card").await?;
            card(other, Some("1700000001.000300"), json!({})).await?;
            let answering = json!({"pending": {"at": chrono::Utc::now().timestamp()}});
            let accepted = Some("Accepted: Go");
            for (slug, sent, detail, settled, answer) in [
                ("sent-card", Some("1700000001.000100"), json!({}), "settled", accepted),
                ("unsent-card", None, json!({}), "closed", accepted),
                ("answering-card", Some("1700000001.000200"), answering, "open", None),
            ] {
                let document = propose(&state, &decider, slug, slug).await?;
                let created = crate::workspace::create_thread_as(
                    &state,
                    decider.actor_id,
                    crate::workspace::CreateThread {
                        org_id: decider.org_id,
                        project_id: Some(decider.project_id),
                        idea: slug.into(),
                        operation_id: format!("thread-{slug}"),
                        attachment_ids: vec![],
                    },
                )
                .await?;
                let thread: Uuid = serde_json::from_value(created["id"].clone())?;
                super::super::thread::attach(&state, &Authority::from(&decider), thread, document)
                    .await?;
                let read = knowledge(&state, &decider, "knowledge.get", json!({"id": document})).await?;
                let revision: Uuid = serde_json::from_value(read["revision"].clone())?;
                card(document, sent, detail).await?;
                accept(
                    &state,
                    &decider,
                    &format!("build-{slug}"),
                    acceptance::Decide {
                        file_id: document,
                        revision,
                        action: "accept".into(),
                        rationale: "Go".into(),
                    },
                    acceptance::Channel::Studio,
                    Request {
                        thread_id: thread,
                        destination: Destination::Local,
                    },
                )
                .await?;
                assert_eq!(
                    shown(document).await?,
                    (settled.to_owned(), answer.map(str::to_owned))
                );
                assert_eq!(shown(other).await?, ("open".to_owned(), None));
            }
            Ok(())
        })
        .await
    }
}
