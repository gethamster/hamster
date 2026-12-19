//! Contract citations are untrusted identifiers. A link requires a matching
//! pinned document and the same read permission as opening that document.
use super::*;
use std::collections::BTreeSet;

/// A task contract has been frozen but has not yet been judged. Its pre-coding
/// checkout is allowed to precede the head. No result is borrowed from that checkout.
pub(super) fn pending(binding: &Value, receipt: &Value, checkout: &str, mode: &str) -> Vec<Value> {
    let Some(pin) = binding["scope"]["contentSha256"].as_str() else {
        return vec![];
    };
    if receipt["verdictTrusted"] != true
        || receipt["verdictScope"] != pin
        || receipt["verdictRevision"] != binding["revision"]
        || receipt["workingDirectory"]
            .as_str()
            .and_then(|d| d.rsplit('/').next())
            != Some(checkout)
    {
        return vec![];
    }
    binding["verdictContract"]["obligations"].as_array().into_iter().flatten().map(|row|json!({
        "name":row["id"],"resultKind":"Task verdict","requirementId":row["id"].as_str().map(|id| studio_core::verdict::requirement_id(pin, binding["revision"].as_str().unwrap_or(pin), id)),"mandatory":row["mandatory"],"displayName":row["claim"],"state":"pending","reportOnly":true,"explanation":row["claim"],"falsifier":row["falsifier"],"limitations":row["limitations"].as_str(),
        "decisionRef":row["decisionRef"],"verdictMode":mode,"verdictSource":receipt["verdictSource"],
        "verdictScope":pin,"verdictRevision":binding["revision"],"verdictFreeze":format!("scope-freeze:{pin}")
    })).collect()
}

fn citation<'a>(check: &Value, binding: &'a Value) -> Option<(&'static str, &'a Value)> {
    if check["reportOnly"] != true
        || (!check["contractHash"].is_string() && !check["verdictFreeze"].is_string())
    {
        return None;
    }
    let scope = &binding["scope"];
    if let Some(reference) = check["decisionRef"].as_str().filter(|s| !s.is_empty()) {
        // Derived checks cite a Knowledge snapshot. Resolve only its exact
        // decision inside this binding, then apply the usual read checks.
        if check["modelProofEvidenceId"].is_number() {
            let (id, revision) = reference.rsplit_once('@')?;
            if revision.is_empty() || binding["revision"] != revision {
                return None;
            }
            let mut docs = binding["decisions"]
                .as_array()?
                .iter()
                .filter(|doc| doc["fileId"] == id);
            let doc = docs.next()?;
            return docs.next().is_none().then_some(("decision", doc));
        }
        let mut matches = [
            ("decisions", "decision"),
            ("method", "rule"),
            ("readOnDemand", "knowledge"),
            ("references", "knowledge"),
        ]
        .into_iter()
        .flat_map(|(field, kind)| {
            binding[field]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |doc| (kind, doc))
        })
        .filter(|(_, doc)| doc["fileId"] == reference || doc["path"] == reference);
        let source = matches.next()?;
        return matches.next().is_none().then_some(source);
    }
    if check["verdictFreeze"].is_string()
        && check["verdictScope"].is_string()
        && check["verdictScope"] == scope["contentSha256"]
        && check["verdictRevision"] == binding["revision"]
    {
        return Some((
            if check["verdictSource"] == "chief_request" {
                "ask"
            } else {
                "guidance"
            },
            scope,
        ));
    }
    None
}

pub(super) async fn attach(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    binding: &Value,
    checks: &mut [Value],
) -> AppResult<()> {
    let candidates: Vec<_> = checks
        .iter_mut()
        .enumerate()
        .filter_map(|(index, check)| {
            let candidate = citation(check, binding);
            if let Some(obj) = check.as_object_mut() {
                obj.remove("decisionRef");
            }
            let (kind, doc) = candidate?;
            let id = doc["fileId"].as_str()?.parse::<Uuid>().ok()?;
            Some((index, kind, doc, id))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let ids: BTreeSet<_> = candidates.iter().map(|item| item.3).collect();
    let readable = crate::knowledge_files::readable_by_all(
        state,
        org,
        project,
        &[actor],
        ids.into_iter().collect(),
    )
    .await?;
    for (index, kind, doc, id) in candidates {
        if readable.contains(&id) {
            checks[index]["source"] = json!({"kind":kind,"id":id,"title":doc["title"],"revision":binding["revision"],
                    "url":format!("/projects/{project}/knowledge/{id}?version={}",binding["revision"].as_str().unwrap_or_default())});
        }
    }
    Ok(())
}

/// Build client links only after the actor has been authorized for this change.
pub(super) async fn project_status(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change: &Change,
    scope: &str,
) -> Option<Value> {
    if !change.checks.iter().any(|c| c["reportOnly"] == true) {
        return None;
    }
    let retry_eligible = if let Ok(ChangeId::Submission(id)) = ChangeId::parse(&change.id) {
        let allowed = state
            .authz
            .check(actor, org, change.thread_id.unwrap_or_default(), "execute")
            .await
            .is_ok();
        let eligible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM source_submissions s JOIN projects p ON p.id=s.project_id AND p.archived_at IS NULL JOIN team_work w ON w.thread_id=s.thread_id \
             JOIN thread_source_bindings b ON b.thread_id=s.thread_id JOIN our_git_repositories r ON r.id=s.repository_id \
             JOIN project_variables v ON v.project_id=s.project_id AND v.name='VERDICT_MODE' AND v.environment='' AND v.kind='variable' AND v.value IN ('report','enforce') \
             JOIN team_validation_runs f ON f.thread_id=s.thread_id AND f.operation_id='scope-freeze:' || (w.scope_binding->'scope'->>'contentSha256') \
             AND f.command->>0='/sandbox/.system-agent/bin/oss-verdict' AND f.command->>1='freeze' AND f.exit_code=0 AND f.missing_toolchain IS NULL \
             AND f.environment->'verdictTrusted'='true'::jsonb AND f.environment->>'verdictScope'=w.scope_binding->'scope'->>'contentSha256' \
             AND f.environment->>'verdictRevision'=w.scope_binding->>'revision' AND f.environment->>'workingDirectory'='/sandbox/repos/' || \
             COALESCE(b.checkout_paths->>s.repository_id::text, CASE WHEN jsonb_array_length(b.repositories)=1 THEN regexp_replace(r.full_name, '^.*/', '') END) \
             AND length(f.environment->>'verdictStoreSha256')=64 WHERE s.id=$1 AND s.state='pending' AND w.state='completed' \
             AND jsonb_typeof(w.scope_binding->'verdictContract')='object')"
        ).bind(id).fetch_one(&state.pool).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "Studio could not check whether Verdict can run again");
            false
        });
        allowed && eligible
    } else {
        false
    };
    let mut status = studio_core::verdict::status(
        &json!({
            "checks":change.checks,"baseSha":change.base_sha,"threadId":change.thread_id,"state":change.state,"headSha":change.head_sha,"retryEligible":retry_eligible,
            "latestChangeId":change.latest_change_id,
            "verdictSettingsUrl":format!("/#settings/projects/{project}/variables")
        }),
        scope,
    )?;
    for row in status["obligations"].as_array_mut().into_iter().flatten() {
        if let Some(id) = row["id"].as_str() {
            row["evidence_url"] = json!(requirement_link(project, &change.id, id));
        }
    }
    if change.id.starts_with("submission:")
        && let Ok(items) = crate::media::on_target(
            state,
            actor,
            org,
            project,
            &crate::media::TargetRef::Change(change.id.clone()),
        )
        .await
    {
        let screenshots:Vec<_>=items.into_iter().filter(|i|matches!(i.media.kind,crate::media::Kind::Image)).map(|item|{
            let binding=studio_core::verdict::image_binding(Some(&change.head_sha), item.attachment.head_sha.as_deref());
            json!({"id":item.media.id,"caption":item.media.caption,"side":item.attachment.side,
                "status":if binding == "previous" {"out_of_date"} else {"passed"},"binding":binding,"url":format!("/api/v1/media/{}",item.media.id)})
        }).collect();
        status["screenshots"] = json!(screenshots);
    }
    Some(status)
}

fn requirement_link(project: Uuid, change: &str, requirement: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("tab", "evidence")
        .append_pair("obligation", requirement)
        .finish();
    format!("/projects/{project}/changes/{change}?{query}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verdict_coverage_duplicate_name_reorder_keeps_display_and_link_identity() {
        let task = studio_core::verdict::requirement_id("task", "rev", "same");
        let project = studio_core::verdict::requirement_id("project", "rev", "same");
        let rows = |ids: &[&str]| {
            ids.iter().map(|id| json!({"name":"same","requirementId":id,
            "state":"passed","reportOnly":true,"explanation":id,"contractHash":"digest","decision":"accept"})).collect::<Vec<_>>()
        };
        let read = |ids: &[&str]| {
            studio_core::verdict::status(&json!({"checks":rows(ids)}), "thread").unwrap()
        };
        let before = read(&[&task, &project]);
        let after = read(&[&project, &task]);
        for id in [&task, &project] {
            for status in [&before, &after] {
                let row = status["obligations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["id"] == *id)
                    .unwrap();
                let link = requirement_link(Uuid::nil(), "change", row["id"].as_str().unwrap());
                let parsed = url::Url::parse(&format!("https://example.test{link}")).unwrap();
                assert_eq!(
                    parsed
                        .query_pairs()
                        .find(|(k, _)| k == "obligation")
                        .unwrap()
                        .1,
                    id.as_str()
                );
            }
        }
        assert_ne!(task, project);
    }
    #[test]
    fn pending_needs_a_matching_pre_coding_receipt_and_never_has_a_result() {
        let binding = json!({"revision":"rev","scope":{"contentSha256":"abc"},"verdictContract":{"obligations":[{"id":"model","claim":"shows model"}]}});
        let mut receipt = json!({"verdictTrusted":true,"verdictScope":"abc","verdictRevision":"rev","workingDirectory":"/repos/shop","verdictSource":"chief_request"});
        let rows = pending(&binding, &receipt, "shop", "report");
        assert_eq!(rows[0]["state"], "pending");
        assert!(rows[0]["verdictId"].is_null());
        assert_eq!(citation(&rows[0], &binding).unwrap().0, "ask");
        assert!(pending(&binding, &receipt, "other", "report").is_empty());
        receipt["verdictTrusted"] = json!(false);
        assert!(pending(&binding, &receipt, "shop", "report").is_empty());
    }
    #[test]
    fn only_pinned_sources_resolve_and_a_stale_request_has_no_link() {
        let binding = json!({"revision":"rev","scope":{"fileId":"one","contentSha256":"pin"},
            "decisions":[{"fileId":"two","path":"decisions/cache.md"}],"method":[{"fileId":"three"}]});
        let mut check = json!({"reportOnly":true,"contractHash":"hash","verdictScope":"pin","verdictSource":"chief_request","verdictRevision":"rev","verdictFreeze":"receipt"});
        assert_eq!(citation(&check, &binding).unwrap().0, "ask");
        check["verdictScope"] = json!("different");
        assert!(citation(&check, &binding).is_none());
        for (reference, kind) in [
            ("decisions/cache.md", "decision"),
            ("two", "decision"),
            ("three", "rule"),
        ] {
            check["decisionRef"] = json!(reference);
            assert_eq!(citation(&check, &binding).unwrap().0, kind);
        }
        check["modelProofEvidenceId"] = json!(4);
        check["decisionRef"] = json!("two@rev");
        assert_eq!(citation(&check, &binding).unwrap().0, "decision");
        for reference in ["two@other", "three@rev", "two"] {
            check["decisionRef"] = json!(reference);
            assert!(citation(&check, &binding).is_none());
        }
        check["decisionRef"] = json!("https://example.invalid");
        assert!(citation(&check, &binding).is_none());
    }
}
