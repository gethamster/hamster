//! What the decision model may be shown (features/slack-and-teams-team-bots-no-trial-phase.md
//! §5.1, §5.5): the project's knowledge, active threads and Signals issues, each kept only
//! when every member of the organization may read it. Retrieval runs before the model and
//! vetoes it when nothing clears a floor. The scoring and merging here are pure.
use super::decide::{Candidate, Source};
use crate::{AppState, error::AppResult, knowledge_files::graph::tokens};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::HashSet;
use uuid::Uuid;

/// Candidates searched per source, and kept in all for the model.
const SEARCH_LIMIT: usize = 12;
pub(super) const KEEP: usize = 3;
// ponytail: floor 0 means any BM25 hit reaches the model. Scores scale with query length, so
// the floor is set from trial-mode data, not guessed (feature note §14).
const KNOWLEDGE_FLOOR: f64 = 0.0;
/// Active threads read per burst, newest first, before scoring.
const THREAD_POOL: i64 = 300;
/// A thread needs this score: a title word counts 2 and a brief-only word counts 1.
const THREAD_FLOOR: f64 = 4.0;
/// A Signals issue needs this many words in common with the burst…
const SIGNALS_MIN_TERMS: usize = 2;
/// …and must have been seen this recently.
const SIGNALS_WINDOW_DAYS: i64 = 14;
/// Stemmed symptom/failure indicators used when a burst only overlaps a Signals issue's
/// service/environment name (e.g. `foundry` + `hosted` matching `foundry-host`), so routine
/// service mentions and planned-maintenance PSAs do not retrieve unrelated open issues.
const SIGNALS_SYMPTOM_TERMS: &[&str] = &[
    "error",
    "fail",
    "failure",
    "500",
    "500s",
    "502",
    "502s",
    "503",
    "503s",
    "504",
    "504s",
    "5xx",
    "4xx",
    "outage",
    "down",
    "crash",
    "timeout",
    "slow",
    "latency",
    "spike",
    "broken",
    "bug",
    "incident",
    "alert",
    "unhealthy",
    "degrad",
    "degradation",
    "oom",
    "panic",
    "exception",
    "refus",
    "unreachable",
    "stuck",
    "stall",
    "drop",
    "flak",
    "flaky",
];
/// Chat words matched against a thread's brief: its start is what states the work.
const BRIEF_CHARS: usize = 2_000;

/// One item a source found, before it is labelled for the model.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Hit {
    pub source: Source,
    pub id: String,
    pub title: String,
    pub kind: String,
    pub standing: String,
    /// The stored status behind a knowledge standing; empty for other sources.
    pub status: String,
    pub snippet: String,
    pub score: f64,
}

/// Up to `KEEP` candidates from the three sources, labelled `K1`… in order. Sources take
/// turns, best first, knowledge then threads then Signals, so one source does not crowd out
/// the others. Scores from different sources are not comparable, so none is compared. The
/// order matters: a tie in the model's answers goes to the earlier candidate (`decide::combine`).
pub(super) fn merge(knowledge: Vec<Hit>, threads: Vec<Hit>, signals: Vec<Hit>) -> Vec<Candidate> {
    let mut lanes = [knowledge, threads, signals].map(|lane| lane.into_iter());
    let mut kept = Vec::new();
    'turns: loop {
        let mut any = false;
        for lane in &mut lanes {
            let Some(hit) = lane.next() else { continue };
            any = true;
            kept.push(Candidate {
                label: format!("K{}", kept.len() + 1),
                source: hit.source,
                id: hit.id,
                title: hit.title,
                kind: hit.kind,
                standing: hit.standing,
                status: hit.status,
                snippet: hit.snippet,
                score: hit.score,
            });
            if kept.len() == KEEP {
                break 'turns;
            }
        }
        if !any {
            break;
        }
    }
    kept
}

fn word_set(text: &str) -> HashSet<String> {
    tokens(text).into_iter().collect()
}

fn has_signals_symptom_term(query: &HashSet<String>) -> bool {
    query
        .iter()
        .any(|w| SIGNALS_SYMPTOM_TERMS.contains(&w.as_str()))
}

/// How well a thread's words match the burst's: each distinct burst word counts 2 when it is
/// in the title and 1 when only in the brief.
pub(super) fn thread_score(query: &HashSet<String>, title: &str, brief: &str) -> f64 {
    let title = word_set(title);
    let brief = word_set(&brief.chars().take(BRIEF_CHARS).collect::<String>());
    query
        .iter()
        .map(|w| {
            if title.contains(w) {
                2.0
            } else if brief.contains(w) {
                1.0
            } else {
                0.0
            }
        })
        .sum()
}

/// Threads that clear `THREAD_FLOOR`, best first. `rows` are `(id, title, brief, phase)`.
pub(super) fn thread_hits(
    query: &HashSet<String>,
    rows: &[(Uuid, String, String, String)],
) -> Vec<Hit> {
    let mut hits: Vec<Hit> = rows
        .iter()
        .filter_map(|(id, title, brief, phase)| {
            let score = thread_score(query, title, brief);
            (score >= THREAD_FLOOR).then(|| Hit {
                source: Source::Thread,
                id: id.to_string(),
                title: title.clone(),
                kind: "thread".into(),
                standing: phase.clone(),
                status: String::new(),
                snippet: brief.chars().take(300).collect(),
                score,
            })
        })
        .collect();
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(SEARCH_LIMIT);
    hits
}

/// The only fields of a Signals issue the model or a post may see: what the issue is, where,
/// and when. Never telemetry values (feature note §5.5). The finding's summary, when the list
/// carries one, is its own words about the issue.
pub(super) fn signals_hits(
    query: &HashSet<String>,
    items: &[Value],
    now: DateTime<Utc>,
) -> Vec<Hit> {
    let text =
        |item: &Value, field: &str| item[field].as_str().unwrap_or_default().trim().to_owned();
    let mut hits: Vec<Hit> = items
        .iter()
        .filter_map(|item| {
            let id = Uuid::parse_str(item["id"].as_str()?).ok()?;
            let last_seen = DateTime::parse_from_rfc3339(item["last_seen_at"].as_str()?).ok()?;
            if now - last_seen.with_timezone(&Utc) > Duration::days(SIGNALS_WINDOW_DAYS) {
                return None;
            }
            let (kind, service, environment) = (
                text(item, "kind"),
                text(item, "service"),
                text(item, "environment"),
            );
            let summary = text(item, "summary");
            let place_words = word_set(&format!("{service} {environment}"));
            let detail_words: HashSet<String> = word_set(&format!("{summary} {kind}"))
                .into_iter()
                .filter(|w| !place_words.contains(w))
                .collect();
            let issue_words: HashSet<String> = place_words.union(&detail_words).cloned().collect();
            let shared = query.intersection(&issue_words).count();
            if shared < SIGNALS_MIN_TERMS {
                return None;
            }
            let detail_overlap = query.intersection(&detail_words).next().is_some();
            if !detail_overlap && !has_signals_symptom_term(query) {
                return None;
            }
            let title = if summary.is_empty() {
                format!("{kind} on {service}")
            } else {
                summary
            };
            let place = [service, environment]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            Some(Hit {
                source: Source::Signals,
                id: id.to_string(),
                title: title.chars().take(160).collect(),
                kind: kind.clone(),
                standing: "open".into(),
                status: String::new(),
                snippet: format!(
                    "{kind} issue ({place}), last seen {}",
                    last_seen.format("%Y-%m-%d")
                ),
                score: shared as f64,
            })
        })
        .collect();
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(SEARCH_LIMIT);
    hits
}

/// Candidates for the burst, kept only when every member of the organization may read them:
/// the floor the feature note sets while the channel's real audience is unknown. A source
/// that is not set up or fails adds nothing; knowledge failing fails the retrieval.
// ponytail: members × candidates permission checks per burst, through each source's own
// read rule; fine for internal workspaces (D12). Cache per revision if bursts get frequent.
pub(super) async fn retrieve(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    text: &str,
) -> AppResult<Vec<Candidate>> {
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM memberships WHERE org_id=$1 AND active AND authz_member_valid($1,user_id)",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    if members.is_empty() {
        return Ok(Vec::new());
    }
    let query = word_set(text);
    let knowledge = knowledge_hits(state, org, project, &members, text).await?;
    let threads = match thread_candidates(state, org, project, &members, &query).await {
        Ok(hits) => hits,
        Err(error) => {
            tracing::warn!(%error, "ambient thread retrieval failed");
            Vec::new()
        }
    };
    let signals = match signals_candidates(state, org, project, &members, &query).await {
        Ok(hits) => hits,
        // Not set up, or no telemetry yet: nothing to offer, not a failure.
        Err(error) => {
            tracing::debug!(%error, "ambient Signals retrieval skipped");
            Vec::new()
        }
    };
    Ok(merge(knowledge, threads, signals))
}

async fn knowledge_hits(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    members: &[Uuid],
    text: &str,
) -> AppResult<Vec<Hit>> {
    let graph = crate::knowledge_files::system_graph(state, project).await?;
    let hits: Vec<(Uuid, f64)> = graph
        .search(text, None, &[], SEARCH_LIMIT)
        .into_iter()
        .filter(|(id, score)| {
            *score > KNOWLEDGE_FLOOR
                && !graph.summary(*id)["type"]
                    .as_str()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case("term")
        })
        .collect();
    let readable = crate::knowledge_files::readable_by_all(
        state,
        org,
        project,
        members,
        hits.iter().map(|(id, _)| *id).collect(),
    )
    .await?;
    Ok(hits
        .into_iter()
        .filter(|(id, _)| readable.contains(id))
        .take(KEEP)
        .map(|(id, score)| {
            let summary = graph.summary(id);
            Hit {
                source: Source::Knowledge,
                id: id.to_string(),
                title: summary["title"].as_str().unwrap_or_default().to_owned(),
                kind: summary["type"].as_str().unwrap_or_default().to_owned(),
                standing: graph.standing(id).to_owned(),
                status: summary["status"].as_str().unwrap_or_default().to_owned(),
                snippet: graph.snippet(id, text).chars().take(300).collect(),
                score,
            }
        })
        .collect())
}

/// Active threads of the project that every member may read, by the thread list's own rule
/// (`authz.filter_visible`, action `read`).
async fn thread_candidates(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    members: &[Uuid],
    query: &HashSet<String>,
) -> AppResult<Vec<Hit>> {
    let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT r.id,t.title,t.brief,t.phase FROM resources r JOIN workspace_threads t ON t.id=r.id \
         WHERE r.org_id=$1 AND r.project_id=$2 AND t.phase<>'released' ORDER BY r.updated_at DESC LIMIT $3",
    )
    .bind(org)
    .bind(project)
    .bind(THREAD_POOL)
    .fetch_all(&state.pool)
    .await?;
    let mut hits = thread_hits(query, &rows);
    let mut visible: HashSet<Uuid> = hits
        .iter()
        .filter_map(|h| Uuid::parse_str(&h.id).ok())
        .collect();
    for member in members {
        if visible.is_empty() {
            break;
        }
        let ids: Vec<Uuid> = visible.iter().copied().collect();
        visible = state
            .authz
            .filter_visible(*member, org, ids, "read")
            .await?
            .into_iter()
            .collect();
    }
    hits.retain(|h| Uuid::parse_str(&h.id).is_ok_and(|id| visible.contains(&id)));
    Ok(hits)
}

/// Signals issues, when every member has project read access: Signals has no read rule finer
/// than the project's (`telemetry::scope`).
async fn signals_candidates(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    members: &[Uuid],
    query: &HashSet<String>,
) -> AppResult<Vec<Hit>> {
    for member in members {
        state.authz.check(*member, org, project, "read").await?;
    }
    let items = crate::telemetry::records(state, members[0], org, project, Some("issues")).await?;
    Ok(signals_hits(query, &items, Utc::now()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hit(source: Source, id: &str, score: f64) -> Hit {
        Hit {
            source,
            id: id.into(),
            title: id.into(),
            kind: String::new(),
            standing: String::new(),
            status: String::new(),
            snippet: String::new(),
            score,
        }
    }

    #[test]
    fn sources_take_turns_and_keep_at_most_three() {
        let k = vec![
            hit(Source::Knowledge, "k1", 9.0),
            hit(Source::Knowledge, "k2", 8.0),
        ];
        let t = vec![
            hit(Source::Thread, "t1", 5.0),
            hit(Source::Thread, "t2", 4.0),
        ];
        let s = vec![hit(Source::Signals, "s1", 3.0)];
        let kept = merge(k.clone(), t.clone(), s.clone());
        let order: Vec<_> = kept
            .iter()
            .map(|c| (c.label.as_str(), c.id.as_str()))
            .collect();
        assert_eq!(order, [("K1", "k1"), ("K2", "t1"), ("K3", "s1")]);
        assert_eq!(kept[2].source, Source::Signals);
        // An empty source gives its turn to the next.
        let kept = merge(k, t, Vec::new());
        let ids: Vec<_> = kept.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["k1", "t1", "k2"]);
        assert!(merge(Vec::new(), Vec::new(), Vec::new()).is_empty());
    }

    #[test]
    fn a_thread_must_share_enough_words() {
        let query = word_set("Who owns the billing webhook retry failures on staging?");
        let row = |title: &str, brief: &str| {
            (
                Uuid::new_v4(),
                title.to_owned(),
                brief.to_owned(),
                "building".to_owned(),
            )
        };
        let rows = [
            row("Fix billing webhook retry", "Stripe retries fail"),
            row("Redesign the settings page", "billing is mentioned once"),
            row("Unrelated", "Nothing in common"),
        ];
        let hits = thread_hits(&query, &rows);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].title, "Fix billing webhook retry");
        assert_eq!(
            (hits[0].source, hits[0].standing.as_str()),
            (Source::Thread, "building")
        );
    }

    #[test]
    fn a_signals_hit_carries_metadata_only() {
        let now = DateTime::parse_from_rfc3339("2026-11-23T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let id = Uuid::new_v4();
        let issue = json!({
            "id": id.to_string(), "kind": "http_errors", "service": "checkout-api",
            "environment": "production", "last_seen_at": "2026-11-22T08:00:00Z",
            "summary": "Checkout API returns 500 after deploy",
            "value": 0.93, "attributes": {"user.email": "a@b.test"}, "threshold": 5,
        });
        let stale = json!({"id": Uuid::new_v4().to_string(), "kind": "http_errors", "service": "checkout-api",
            "environment": "production", "last_seen_at": "2026-10-01T00:00:00Z"});
        let query = word_set("checkout api is returning 500 errors in production since the deploy");
        let hits = signals_hits(&query, &[issue.clone(), stale], now);
        assert_eq!(hits.len(), 1, "{hits:?}");
        let h = &hits[0];
        assert_eq!(h.id, id.to_string());
        assert_eq!(
            h.snippet,
            "http_errors issue (checkout-api, production), last seen 2026-11-22"
        );
        let shown = format!("{} {} {} {}", h.title, h.kind, h.standing, h.snippet);
        assert!(
            !shown.contains("0.93") && !shown.contains("a@b.test"),
            "{shown}"
        );
        // One shared word is not enough.
        assert!(signals_hits(&word_set("production is calm today"), &[issue], now).is_empty());
    }

    #[test]
    fn signals_hits_ignores_place_only_team_psa_and_matches_real_symptoms() {
        let now = DateTime::parse_from_rfc3339("2026-12-16T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let id = Uuid::new_v4();
        let issue = json!({
            "id": id.to_string(),
            "kind": "platform.fleet.error",
            "service": "foundry-host",
            "environment": "hosted",
            "last_seen_at": "2026-12-16T08:00:00Z",
        });
        // Real false positive: mentions "foundry" and "hosted" (which stems to "host") in a
        // planned cutover PSA with no error or symptom terms.
        let psa = word_set(
            "Ok team. I'm ready to switch over foundry. I'll need to freeze things, move over \
             our latest archives, and repoint DNS. I expect foundry to be live, with all our \
             data intact. After that, I'm gonna build up our build/release publishing to start \
             producing builds from the new foundry, and roll hosted with that. Planning to start \
             in around 10 mins unless anybody has any objections @Edwin @Andrew @Eyal @Jeremiah",
        );
        assert!(
            signals_hits(&psa, std::slice::from_ref(&issue), now).is_empty(),
            "planned cutover PSA must not retrieve place-only Signals hit"
        );

        // Positive control 1: real symptom term (503s) alongside service name still matches.
        let symptom_503 =
            word_set("Anyone else seeing 503s on foundry-host right now? Pushes are timing out.");
        let hits = signals_hits(&symptom_503, std::slice::from_ref(&issue), now);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].id, id.to_string());

        // Positive control 2: explicit error term matching kind still matches.
        let error_report =
            word_set("foundry-host is throwing errors right now, builds are failing.");
        let hits = signals_hits(&error_report, &[issue], now);
        assert_eq!(hits.len(), 1, "{hits:?}");
    }
}
