//! A successful Delivery result and its knowledge publication commit together.
use super::*;
#[cfg(test)]
mod tests;

/// The predicate selecting a thread's Delivery results among its documents `d`: the
/// completion reads them, and preview retention runs from the newest one.
macro_rules! delivery_results {
    () => {
        "d.kind='document' AND d.data ? 'deliveryOperationId'"
    };
}
pub(super) use delivery_results;

pub(super) async fn results(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(concat!(
        "SELECT d.id,d.data,d.created_at FROM resources d WHERE d.org_id=$1 AND d.parent_id=$2 AND ",
        delivery_results!(),
        " ORDER BY d.created_at,d.id"
    ))
    .bind(org)
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = rows.iter().map(|row| row.get::<Uuid, _>("id")).collect();
    let mut visible = std::collections::HashSet::with_capacity(ids.len());
    for chunk in ids.chunks(500) {
        for id in state
            .authz
            .filter_visible(actor, org, chunk.to_vec(), "read")
            .await?
        {
            visible.insert(id);
        }
    }
    let mut results = Vec::with_capacity(visible.len());
    for row in rows {
        let id: Uuid = row.get("id");
        if visible.contains(&id) {
            let mut result: Value = row.get("data");
            result["fileId"] = json!(id);
            // When the delivery reported it, for the thread page's timeline.
            result["at"] = json!(row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"));
            results.push(result);
        }
    }
    Ok(results)
}

/// The pull request the Delivery agent's summary links last, when it is in one of the
/// project's GitHub repositories (`full_name`s): the agent includes its URL, and only a
/// linked repository's pull request becomes the thread's `pullRequest`.
pub(crate) fn pull_request(summary: &str, repositories: &[String]) -> Option<String> {
    pull_requests(summary, repositories).pop()
}

pub(super) fn pull_requests(summary: &str, repositories: &[String]) -> Vec<String> {
    static LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/pull/([0-9]{1,10})\b",
        )
        .expect("pull request pattern")
    });
    LINK.captures_iter(summary)
        .filter_map(|link| {
            let repository = repositories
                .iter()
                .find(|name| name.eq_ignore_ascii_case(&link[1]))?;
            Some(format!("https://github.com/{repository}/pull/{}", &link[2]))
        })
        .collect()
}

pub(super) async fn complete(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
    lifecycle: &str,
    owner: AppResult<agent_access::RoleRechecked>,
) -> AppResult<()> {
    if matches!(lifecycle, "failed" | "stopped") {
        return Err(AppError::Conflict(format!(
            "{} work cannot be completed.",
            if lifecycle == "failed" {
                "Failed"
            } else {
                "Stopped"
            }
        )));
    }
    let op = text(args, "operationId", 128)?;
    crate::integrations::operations::validate_operation(op)?;
    let summary = text(args, "summary", 4000)?;
    let row = sqlx::query("SELECT w.project_id,w.scope_binding,p.issuer,p.subject FROM team_work w JOIN agent_principals p ON p.id=w.agent_principal_id WHERE w.thread_id=$1 AND w.org_id=$2 AND w.actor_id=$3 AND p.state='active'")
        .bind(binding.thread).bind(context.organization_id).bind(context.actor_id).fetch_one(&mut **tx).await?;
    let project: Uuid = row.get("project_id");
    let scope: Value = row
        .get::<Option<Value>, _>("scope_binding")
        .ok_or_else(|| AppError::Conflict("Completion requires a bound accepted scope.".into()))?;
    let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_questions WHERE thread_id=$1 AND answer IS NULL AND wait_for_answer) OR EXISTS(SELECT 1 FROM team_coding_attempts WHERE thread_id=$1 AND state IN ('running','uncertain_launch','exited_unobserved','cancel_failed')) OR EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND state='queued')")
        .bind(binding.thread).fetch_one(&mut **tx).await?;
    if busy {
        return Err(AppError::Conflict(
            "Resolve blocking questions, messages and coding attempts before completing.".into(),
        ));
    }
    let new_terms = new_terms(args)?;
    let delivered = delivered(args)?;
    let runs = validation::cited(tx, binding.thread, args).await?;
    recovery::reconcile(tx, binding.thread, &runs).await?;
    let cited: Vec<&Value> = runs.iter().map(|run| &run["operationId"]).collect();
    let fingerprint = hex::encode(Sha256::digest(
        serde_json::to_vec(&json!([
            op,
            summary,
            cited,
            binding.generation,
            &scope,
            &new_terms
        ]))
        .map_err(anyhow::Error::from)?,
    ));
    let prior = sqlx::query("SELECT id,data FROM resources WHERE parent_id=$1 AND org_id=$2 AND kind='document' AND data->>'deliveryOperationId'=$3")
        .bind(binding.thread).bind(context.organization_id).bind(op).fetch_optional(&mut **tx).await?;
    let file = if let Some(prior) = prior {
        let data: Value = prior.get("data");
        if data["deliveryRequestSha256"] != fingerprint {
            return Err(AppError::Conflict(
                "Completion operation already has a different result.".into(),
            ));
        }
        prior.get("id")
    } else {
        Uuid::new_v4()
    };
    let path = format!("results/{}/{file}.md", binding.thread);
    // The newest terminology check of this generation, reported, never blocking.
    let terminology: Option<Value> = sqlx::query_scalar("SELECT environment->'findings' FROM team_validation_runs WHERE thread_id=$1 AND generation=$2 AND command='[\"system\",\"terminology-check\"]'::jsonb ORDER BY recorded_at DESC LIMIT 1")
        .bind(binding.thread).bind(binding.generation).fetch_optional(&mut **tx).await?.flatten();
    let vocabulary = vocabulary_markdown(terminology.as_ref(), &new_terms);
    let principal =
        json!({"issuer":row.get::<String,_>("issuer"),"subject":row.get::<String,_>("subject")});
    let yaml = |value: &Value| {
        serde_json::to_string(value)
            .map_err(anyhow::Error::from)
            .map_err(AppError::from)
    };
    let content = format!(
        "---\nid: {file}\ntype: Result\ntitle: Delivery result\nsupabuild:\n  links:\n    - rel: references\n      target: {}\ndelivery:\n  thread_id: {}\n  generation: {}\n  principal: {}\n  scope_revision: {}\n---\n# Delivery result\n\nThis result was reported by the bound Delivery agent. Publication does not accept or approve the work.\n\n## Result\n\n{summary}\n\n## Validation recorded by System\n\nEach command below was executed by the thread environment's runtime, which recorded its exit code, code revision and toolchain.\n\n{}{vocabulary}",
        yaml(&scope["scope"]["fileId"])?,
        binding.thread,
        binding.generation,
        yaml(&principal)?,
        yaml(&scope["revision"])?,
        validation::markdown(&runs)
    );
    let publication = format!(
        "team-result:{}",
        hex::encode(Sha256::digest(format!("{}:{op}", binding.thread)))
    );
    let (revision, _) = crate::knowledge_files::apply_system_tx(
        tx,
        project,
        context.actor_id,
        &publication,
        None,
        vec![(file, path.clone(), content.clone())],
        &crate::knowledge_files::storage::Storage::configured()?,
    )
    .await?;
    // The result inherits its delivery thread's team visibility. It is
    // never widened to everyone who can read the containing project.
    let data = json!({"terminology":terminology,"newTerms":new_terms,"format":"okf","fileId":file,"projectId":project,"title":"Delivery result","path":path,"revision":revision,"contentSha256":hex::encode(Sha256::digest(content.as_bytes())),"deleted":false,"deliveryOperationId":op,"deliveryRequestSha256":fingerprint,"deliveryPrincipal":principal,"deliveryGeneration":binding.generation,"scopeRevision":scope["revision"],"validationRuns":runs,"delivered":delivered});
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6) ON CONFLICT(id) DO NOTHING")
        .bind(file).bind(context.organization_id).bind(project).bind(binding.thread).bind(context.actor_id).bind(data).execute(&mut **tx).await?;
    // Storage I/O must not outlive the current principal, generation or grant.
    let (live, _) = minion::active(state, binding.id).await?;
    if live.generation != binding.generation {
        return Err(AppError::Forbidden);
    }
    // The owner's role was re-read before this transaction (`native`): a role sync here
    // would wait on the organization row this transaction holds.
    super::rechecked_thread_grant(state, &owner?, binding.thread).await?;
    state
        .authz
        .check(
            context.actor_id,
            context.organization_id,
            binding.thread,
            "execute",
        )
        .await?;
    if !new_terms.is_empty() {
        // Names delivery reported (made up or taken from neighbouring code) are evidence for the next vocabulary run.
        let text = new_terms
            .iter()
            .map(|t| {
                format!(
                    "{}: {}",
                    t["name"].as_str().unwrap_or(""),
                    t["meaning"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        crate::vocabulary::evidence::record_tx(
            tx,
            context.organization_id,
            project,
            crate::vocabulary::evidence::Source::Delivery,
            &format!("delivery:{}/{op}", binding.thread),
            None,
            &format!("Delivery named concepts the vocabulary lacked:\n{text}"),
        )
        .await?;
    }
    sqlx::query(
        "UPDATE team_work SET state='completed',progress=$2,updated_at=now() WHERE thread_id=$1 AND state NOT IN ('failed','stopped')",
    )
    .bind(binding.thread)
    .bind(summary)
    .execute(&mut **tx)
    .await?;
    super::comments::end(tx, binding.thread).await?;
    // The delivery sandbox's open change is described by what the delivery reports, unless it
    // already has a description.
    if let Some(description) = change_description(delivered["details"].as_str(), Some(summary)) {
        sqlx::query("UPDATE source_submissions SET description=$2 WHERE thread_id=$1 AND source_branch IS NULL AND description IS NULL AND state IN ('pending','held','approved')")
            .bind(binding.thread)
            .bind(description)
            .execute(&mut **tx)
            .await?;
    }
    crate::thread_conversation::record_outcome_once(
        tx,
        binding.thread,
        "completed",
        None,
        delivered["title"].as_str(),
        &file.to_string(),
    )
    .await?;
    Ok(())
}

/// `newTerms`: names the delivery used that the vocabulary lacks, each with what it means.
/// What the thread's status card shows for this result (level 8 of studio-agent-api): the
/// agent's short `title`, its `details` (the session's own words, without the place lines the
/// summary appends) and the `repositories` it changed, from the session's report. All are
/// optional, so an agent that sends none completes as before; the summary still holds the
/// same facts as text.
fn delivered(args: &Value) -> AppResult<Value> {
    fn bounded(value: &Value, max: usize) -> Option<&str> {
        value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= max && !s.contains(['\0', '\n']))
    }
    let title = match args.get("title").filter(|v| !v.is_null()) {
        None => None,
        Some(title) => Some(bounded(title, 120).ok_or_else(|| {
            AppError::Invalid("title is one line of at most 120 characters.".into())
        })?),
    };
    let details = match args.get("details").filter(|v| !v.is_null()) {
        None => None,
        Some(details) => Some(
            details
                .as_str()
                .map(str::trim)
                .filter(|d| !d.is_empty() && d.len() <= 4000 && !d.contains('\0'))
                .ok_or_else(|| {
                    AppError::Invalid("details is text of at most 4000 bytes.".into())
                })?,
        ),
    };
    let Some(items) = args.get("repositories").filter(|v| !v.is_null()) else {
        return Ok(json!({"title": title, "details": details, "repositories": []}));
    };
    let items = items
        .as_array()
        .filter(|a| a.len() <= 20)
        .ok_or_else(|| AppError::Invalid("repositories lists at most 20 repositories.".into()))?;
    let repositories = items
        .iter()
        .map(|item| {
            let name = bounded(&item["name"], 200);
            let branch = bounded(&item["branch"], 255);
            let commit = item["commit"]
                .as_str()
                .filter(|c| (7..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit()));
            let pull_request = match item.get("pullRequest").filter(|v| !v.is_null()) {
                None => Some(None),
                Some(url) => bounded(url, 500).filter(|u| u.starts_with("https://")).map(Some),
            };
            match (name, branch, commit, pull_request) {
                (Some(name), Some(branch), Some(commit), Some(pull_request)) => Ok(
                    json!({"name": name, "branch": branch, "commit": commit, "pullRequest": pull_request}),
                ),
                _ => Err(AppError::Invalid(
                    "Each repository has a name, a branch, a hexadecimal commit and, optionally, an https pullRequest.".into(),
                )),
            }
        })
        .collect::<AppResult<Vec<_>>>()?;
    Ok(json!({"title": title, "details": details, "repositories": repositories}))
}

fn new_terms(args: &Value) -> AppResult<Vec<Value>> {
    let Some(items) = args.get("newTerms").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = items
        .as_array()
        .filter(|a| a.len() <= 20)
        .ok_or_else(|| AppError::Invalid("newTerms lists at most 20 names.".into()))?;
    items
        .iter()
        .map(|item| {
            let name = item["name"].as_str().map(str::trim).unwrap_or_default();
            let meaning = item["meaning"].as_str().map(str::trim).unwrap_or_default();
            if name.is_empty() || name.chars().count() > 64 || meaning.chars().count() > 300 {
                return Err(AppError::Invalid(
                    "Each new term has a name of at most 64 characters and a meaning of at most 300.".into(),
                ));
            }
            Ok(json!({"name":name,"meaning":meaning}))
        })
        .collect()
}

/// The Result's vocabulary sections: the terminology check and the names delivery added.
fn vocabulary_markdown(terminology: Option<&Value>, new_terms: &[Value]) -> String {
    let mut out = String::new();
    if terminology.is_none() {
        out.push_str("\n\n## Terminology\n\nThe terminology check was not run in the environment that completed this work.");
    }
    if let Some(findings) = terminology.and_then(Value::as_array) {
        out.push_str("\n\n## Terminology\n\n");
        if findings.is_empty() {
            out.push_str("No avoided names in the added code and text.");
        } else {
            for f in findings {
                out.push_str(&format!(
                    "- \"{}\" appears {} time(s); the project says \"{}\".\n",
                    f["avoided"].as_str().unwrap_or(""),
                    f["occurrences"],
                    f["preferred"].as_str().unwrap_or("")
                ));
            }
        }
    }
    if !new_terms.is_empty() {
        out.push_str("\n\n## New terms\n\nNames this delivery introduced for concepts the vocabulary lacked:\n\n");
        for t in new_terms {
            out.push_str(&format!(
                "- {}: {}\n",
                t["name"].as_str().unwrap_or(""),
                t["meaning"].as_str().unwrap_or("")
            ));
        }
    }
    out
}

/// A delivery sandbox's change description from its delivery's report: the session's own
/// `details`, else its `summary`, cut at a line end to the length a change keeps, less the room
/// for [`MORE`].
pub(crate) fn change_description(details: Option<&str>, summary: Option<&str>) -> Option<String> {
    let max = crate::source::raise::DESCRIPTION_MAX - MORE.chars().count();
    let text = [details, summary]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|text| !text.is_empty())?
        .replace('\0', "");
    Some(cut(&text, max))
}

/// `text` in at most `max` characters, cut at a line end when one is near.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    // Room for the ellipsis that says it was cut.
    let cut: String = text.chars().take(max - 1).collect();
    let kept = match cut.rfind('\n') {
        Some(end) if end > max / 2 => &cut[..end],
        _ => cut.as_str(),
    };
    format!("{}…", kept.trim_end())
}

/// The last line of a description that leaves out some of what an update changed.
const MORE: &str = "\n\nUpdated again. The thread says what changed.";

/// The description of a change in review after a later delivery updated it: what it says stays
/// whole, because the approver approves all of it, and `update` follows in the room that is left.
/// An update that does not fit whole is cut or left out, and [`MORE`] says so. The same update
/// again adds nothing.
pub(crate) fn updated_description(description: &str, update: &str) -> String {
    const LEAD: &str = "\n\nUpdate: ";
    /// Less than this says nothing useful.
    const LEAST: usize = 40;
    let update = update.trim();
    if update.is_empty() {
        return moved_description(description);
    }
    let said = description.strip_suffix(MORE).unwrap_or(description);
    let cut_before = || {
        said.split(LEAD)
            .skip(1)
            .filter_map(|earlier| earlier.strip_suffix('…'))
            .any(|kept| update.starts_with(kept))
    };
    if said.contains(update) || cut_before() {
        return description.to_owned();
    }
    // The room for the line stays free, so a later update that does not fit can still say so.
    let used = [said, LEAD, MORE].map(|text| text.chars().count());
    let room = crate::source::raise::DESCRIPTION_MAX.saturating_sub(used.iter().sum());
    let whole = update.chars().count() <= room;
    let text = match whole || room >= LEAST {
        true => format!("{said}{LEAD}{}", cut(update, room)),
        false => said.to_owned(),
    };
    match whole && said.len() == description.len() {
        true => text,
        false => moved_description(&text),
    }
}

/// The description of a change that moved to newer code nobody described: it ends with [`MORE`].
/// A text with no room for that line stays as it is, because what it says is never cut.
pub(crate) fn moved_description(description: &str) -> String {
    let full =
        description.chars().count() + MORE.chars().count() > crate::source::raise::DESCRIPTION_MAX;
    if full || description.ends_with(MORE) {
        return description.to_owned();
    }
    format!("{description}{MORE}")
}

/// Whether a delivery on the thread has already reported a result, so what it sends now updates
/// finished work.
pub(crate) async fn delivered_before(
    conn: &mut sqlx::PgConnection,
    thread: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE parent_id=$1 AND kind='document' AND data ? 'deliveryOperationId')")
        .bind(thread)
        .fetch_one(&mut *conn)
        .await?)
}

/// The description a delivery sandbox's change takes when it is submitted after its delivery
/// reported: the thread's newest delivery result. None before any result.
pub(crate) async fn delivered_description(
    conn: &mut sqlx::PgConnection,
    thread: Uuid,
) -> AppResult<Option<String>> {
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as("SELECT (SELECT d.data->'delivered'->>'details' FROM resources d WHERE d.parent_id=$1 AND d.kind='document' AND d.data ? 'deliveryOperationId' ORDER BY d.created_at DESC LIMIT 1),(SELECT w.progress FROM team_work w WHERE w.thread_id=$1 AND w.state='completed')")
        .bind(thread)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row
        .and_then(|(details, summary)| change_description(details.as_deref(), summary.as_deref())))
}
