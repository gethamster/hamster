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
        "name":row["id"],"resultKind":"Task verdict","displayName":row["claim"],"state":"pending","reportOnly":true,"explanation":row["claim"],"falsifier":row["falsifier"],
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
    let mut status = studio_core::verdict::status(
        &json!({
            "checks":change.checks,"threadId":change.thread_id,"state":change.state,"headSha":change.head_sha,
            "verdictSettingsUrl":format!("/#settings/projects/{project}/variables")
        }),
        scope,
    )?;
    for row in status["obligations"].as_array_mut().into_iter().flatten() {
        if let Some(id) = row["obligationId"].as_str().or_else(|| row["id"].as_str()) {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("tab", "evidence")
                .append_pair("obligation", id)
                .finish();
            row["evidence_url"] =
                json!(format!("/projects/{project}/changes/{}?{query}", change.id));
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
            let current=item.attachment.head_sha.as_ref().is_none_or(|h|h.eq_ignore_ascii_case(&change.head_sha));
            json!({"id":item.media.id,"caption":item.media.caption,"side":item.attachment.side,
                "status":if current{"passed"}else{"out_of_date"},"url":format!("/api/v1/media/{}",item.media.id)})
        }).collect();
        status["screenshots"] = json!(screenshots);
    }
    Some(status)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        check["decisionRef"] = json!("https://example.invalid");
        assert!(citation(&check, &binding).is_none());
    }
}
