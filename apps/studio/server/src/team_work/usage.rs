//! An organization's estimated bill for one month, by project, member and thread, for its
//! administrators. The same records and prices as a thread's `spend` (`spend.rs`), limited
//! to the month: model calls made in it, and the part of each sandbox allocation inside it,
//! priced at its size and Docker state.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use chrono::{DateTime, Months, NaiveDate, Utc};
use std::collections::BTreeMap;

/// The most expensive threads the report lists.
const TOP_THREADS: usize = 20;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/admin/organizations/{org}/usage", get(handler))
}

#[derive(serde::Deserialize)]
struct Params {
    /// `YYYY-MM`, UTC; the current month when absent.
    month: Option<String>,
}

/// The UTC month `[start, end)` that `month` names, and its `YYYY-MM` label.
fn window(
    month: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<(DateTime<Utc>, DateTime<Utc>, String)> {
    let label = month.map_or_else(|| now.format("%Y-%m").to_string(), str::to_owned);
    let start = NaiveDate::parse_from_str(&format!("{label}-01"), "%Y-%m-%d")
        .ok()
        .filter(|_| label.len() == 7)
        .ok_or_else(|| AppError::Invalid("Choose a month as YYYY-MM.".into()))?;
    let end = start
        .checked_add_months(Months::new(1))
        .ok_or_else(|| AppError::Invalid("Choose a month as YYYY-MM.".into()))?;
    let at = |day: NaiveDate| day.and_hms_opt(0, 0, 0).map(|t| t.and_utc());
    Ok((
        at(start).ok_or(AppError::Forbidden)?,
        at(end).ok_or(AppError::Forbidden)?,
        label,
    ))
}

/// One thread's billed use in the month.
struct Use {
    thread: Uuid,
    title: String,
    project: (Uuid, String),
    member: (Uuid, String),
    tokens: i64,
    seconds: f64,
    /// Its sandbox time at each allocation's size and Docker rate.
    sandbox_usd: f64,
    /// Whether one of its environments is still allocated, so its cost still grows.
    running: bool,
}

/// One row's amounts; sandbox time is on the bill only once the account site charges it.
fn amounts(tokens: i64, seconds: f64, sandbox: f64, charging: bool) -> Value {
    let models = spend::model_price(tokens);
    json!({
        "billedUsd": models + if charging { sandbox } else { 0.0 },
        "modelUsd": models,
        "sandboxUsd": sandbox,
        "tokens": tokens,
        "sandboxSeconds": seconds.round() as i64,
    })
}

/// Sums `uses` into totals, per project and per member (most expensive first), and the
/// most expensive threads. `charging` says whether the account site charges sandbox time
/// yet.
fn report(month: &str, uses: &[Use], rates: &super::sandbox_prices::Rates) -> Value {
    let charging = rates.charging;
    let cost = |tokens: i64, sandbox: f64| {
        spend::model_price(tokens) + if charging { sandbox } else { 0.0 }
    };
    let group = |key: fn(&Use) -> &(Uuid, String)| {
        let mut sums: BTreeMap<Uuid, (&str, i64, f64, f64)> = BTreeMap::new();
        for u in uses {
            let (id, name) = key(u);
            let entry = sums.entry(*id).or_insert((name, 0, 0.0, 0.0));
            entry.1 += u.tokens;
            entry.2 += u.seconds;
            entry.3 += u.sandbox_usd;
        }
        let mut rows: Vec<_> = sums.into_iter().collect();
        rows.sort_by(|a, b| cost(b.1.1, b.1.3).total_cmp(&cost(a.1.1, a.1.3)));
        rows.into_iter()
            .map(|(id, (name, tokens, seconds, sandbox))| {
                let mut row = amounts(tokens, seconds, sandbox, charging);
                row["id"] = json!(id);
                row["name"] = json!(name);
                row
            })
            .collect::<Vec<_>>()
    };
    let mut threads: Vec<&Use> = uses.iter().collect();
    threads.sort_by(|a, b| cost(b.tokens, b.sandbox_usd).total_cmp(&cost(a.tokens, a.sandbox_usd)));
    json!({
        "billed": true,
        "month": month,
        "sandboxCharging": charging,
        "sandboxPricesCurrent": rates.current,
        "threadCount": uses.len(),
        "total": amounts(
            uses.iter().map(|u| u.tokens).sum(),
            uses.iter().map(|u| u.seconds).sum(),
            uses.iter().map(|u| u.sandbox_usd).sum(),
            charging,
        ),
        "projects": group(|u| &u.project),
        "members": group(|u| &u.member),
        "threads": threads.into_iter().take(TOP_THREADS).map(|u| {
            let mut row = amounts(u.tokens, u.seconds, u.sandbox_usd, charging);
            row["id"] = json!(u.thread);
            row["title"] = json!(u.title);
            row["projectName"] = json!(u.project.1);
            row["memberName"] = json!(u.member.1);
            row["running"] = json!(u.running);
            row
        }).collect::<Vec<_>>(),
    })
}

async fn handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Query(params): Query<Params>,
) -> AppResult<Json<Value>> {
    if !state
        .authz
        .permissions(user.user_id, org, org, &["manage_org"])
        .await?
        .allows("manage_org")
    {
        return Err(AppError::Forbidden);
    }
    let (start, end, month) = window(params.month.as_deref(), Utc::now())?;
    let decisions = decisions(&state.pool, org, start, end).await?;
    if !spend::billed(&state) {
        return Ok(Json(
            json!({"billed": false, "month": month, "decisions": decisions}),
        ));
    }
    // ponytail: one pass over the organization's threads; page or pre-aggregate if an
    // organization's threads in a month make this slow.
    let rows = sqlx::query(
        "WITH t AS (SELECT thread_id, org_id, project_id, actor_id, conversation_id FROM team_work WHERE org_id=$1), \
         m AS (SELECT t.thread_id, sum((p.completion->>'input_tokens')::bigint \
                 + (p.completion->>'output_tokens')::bigint)::bigint AS tokens \
           FROM t JOIN model_interactive_budgets b ON b.org_id=t.org_id AND b.conversation_id=t.conversation_id \
           JOIN model_call_permits p ON p.interactive_budget_id=b.id \
           JOIN model_connections c ON c.id=p.connection_id \
           WHERE c.ownership='platform' AND p.provider_connection_id IS NULL AND NOT p.native_call \
             AND p.created_at>=$2 AND p.created_at<$3 GROUP BY 1), \
         e AS (SELECT t.thread_id, sum(extract(epoch FROM LEAST(COALESCE(d.revoked_at, now()), $3) \
                 - GREATEST(d.created_at, $2)))::float8 AS seconds, \
                 bool_or(d.revoked_at IS NULL) AS running \
           FROM t JOIN team_delivery_bindings d ON d.thread_id=t.thread_id \
           WHERE d.created_at<$3 AND COALESCE(d.revoked_at, now())>$2 GROUP BY 1) \
         SELECT t.thread_id, COALESCE(wt.title, 'Untitled thread') AS title, \
           t.project_id, COALESCE(p.name, 'Unknown project') AS project, \
           t.actor_id, COALESCE(u.name, 'Unknown member') AS member, \
           COALESCE(m.tokens, 0) AS tokens, COALESCE(e.seconds, 0) AS seconds, \
           COALESCE(e.running, false) AS running \
         FROM t LEFT JOIN m USING (thread_id) LEFT JOIN e USING (thread_id) \
         LEFT JOIN workspace_threads wt ON wt.id=t.thread_id \
         LEFT JOIN projects p ON p.id=t.project_id LEFT JOIN users u ON u.id=t.actor_id \
         WHERE m.tokens IS NOT NULL OR e.seconds IS NOT NULL",
    )
    .bind(org)
    .bind(start)
    .bind(end)
    .fetch_all(&state.pool)
    .await?;
    // Each thread's sandbox time in the month by the size and Docker state it ran at.
    let allocated = sqlx::query_as::<_, (Uuid, Option<String>, Option<bool>, f64)>(
        "SELECT d.thread_id, d.sandbox_size, d.sandbox_docker, \
           sum(extract(epoch FROM LEAST(COALESCE(d.revoked_at, now()), $3) \
             - GREATEST(d.created_at, $2)))::float8 \
         FROM team_work t JOIN team_delivery_bindings d ON d.thread_id=t.thread_id \
         WHERE t.org_id=$1 AND d.created_at<$3 AND COALESCE(d.revoked_at, now())>$2 \
         GROUP BY 1, 2, 3",
    )
    .bind(org)
    .bind(start)
    .bind(end)
    .fetch_all(&state.pool)
    .await?;
    let rates = super::sandbox_prices::current(&state).await;
    let mut sandbox: BTreeMap<Uuid, Vec<spend::Allocated>> = BTreeMap::new();
    for (thread, size, docker, seconds) in allocated {
        sandbox.entry(thread).or_default().push(spend::Allocated {
            size,
            docker,
            seconds,
        });
    }
    let uses: Vec<Use> = rows
        .into_iter()
        .map(|row| {
            let thread: Uuid = row.get("thread_id");
            let (_, sandbox_usd) = sandbox
                .get(&thread)
                .map_or((0.0, 0.0), |a| spend::sandbox_price(&rates, a));
            Use {
                thread,
                title: row.get("title"),
                project: (row.get("project_id"), row.get("project")),
                member: (row.get("actor_id"), row.get("member")),
                tokens: row.get("tokens"),
                seconds: row.get("seconds"),
                sandbox_usd,
                running: row.get("running"),
            }
        })
        .collect();
    let mut report = report(&month, &uses, &rates);
    report["decisions"] = decisions;
    if let Some(page) = spend::billing_page(&state) {
        report["accountSite"] = json!(page);
    }
    Ok(Json(report))
}

/// The chat bot's decision calls in the month (features/slack-and-teams-team-bots.md §11): the
/// calls that reached a decision model, their input tokens and the cost the provider reported,
/// in total and per project. A decision with no project (a direct message outside any project)
/// counts in the total only.
async fn decisions(
    pool: &sqlx::PgPool,
    org: Uuid,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> AppResult<Value> {
    let rows = sqlx::query(
        "SELECT d.project_id, p.name, count(*) AS calls, \
           COALESCE(sum(d.input_tokens), 0)::bigint AS tokens, \
           COALESCE(sum(d.cost_usd), 0)::float8 AS cost, \
           count(*) FILTER (WHERE d.cost_usd IS NULL) AS unpriced \
         FROM chat_decisions d JOIN chat_installs i ON i.id=d.install_id \
         LEFT JOIN projects p ON p.id=d.project_id \
         WHERE i.org_id=$1 AND d.created_at>=$2 AND d.created_at<$3 AND d.input_tokens IS NOT NULL \
         GROUP BY 1, 2",
    )
    .bind(org)
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await?;
    let rows: Vec<Decisions> = rows
        .into_iter()
        .map(|row| Decisions {
            project: row.get::<Option<Uuid>, _>("project_id").map(|id| {
                (
                    id,
                    row.get::<Option<String>, _>("name")
                        .unwrap_or_else(|| "Unknown project".into()),
                )
            }),
            calls: row.get("calls"),
            tokens: row.get("tokens"),
            cost: row.get("cost"),
            unpriced: row.get("unpriced"),
        })
        .collect();
    Ok(decision_report(&rows))
}

/// One project's decision calls in the month; `project` is `None` for calls outside a project.
struct Decisions {
    project: Option<(Uuid, String)>,
    calls: i64,
    tokens: i64,
    cost: f64,
    /// Calls whose provider reported no cost.
    unpriced: i64,
}

fn decision_report(rows: &[Decisions]) -> Value {
    let amounts = |calls: i64, tokens: i64, cost: f64, unpriced: i64| json!({"calls": calls, "inputTokens": tokens, "costUsd": cost, "unpricedCalls": unpriced});
    let mut projects: Vec<&Decisions> = rows.iter().filter(|r| r.project.is_some()).collect();
    projects.sort_by(|a, b| b.cost.total_cmp(&a.cost).then(b.tokens.cmp(&a.tokens)));
    let mut total = amounts(
        rows.iter().map(|r| r.calls).sum(),
        rows.iter().map(|r| r.tokens).sum(),
        rows.iter().map(|r| r.cost).sum(),
        rows.iter().map(|r| r.unpriced).sum(),
    );
    total["projects"] = projects
        .into_iter()
        .filter_map(|r| {
            let (id, name) = r.project.as_ref()?;
            let mut row = amounts(r.calls, r.tokens, r.cost, r.unpriced);
            row["id"] = json!(id);
            row["name"] = json!(name);
            Some(row)
        })
        .collect();
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_roll_up_per_project_most_expensive_first() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let report = decision_report(&[
            Decisions {
                project: Some((a, "Alpha".into())),
                calls: 3,
                tokens: 3000,
                cost: 0.0001,
                unpriced: 0,
            },
            Decisions {
                project: None,
                calls: 1,
                tokens: 500,
                cost: 0.0,
                unpriced: 1,
            },
            Decisions {
                project: Some((b, "Beta".into())),
                calls: 2,
                tokens: 9000,
                cost: 0.0004,
                unpriced: 1,
            },
        ]);
        assert_eq!(report["calls"], 6);
        assert_eq!(report["inputTokens"], 12500);
        assert!((report["costUsd"].as_f64().unwrap() - 0.0005).abs() < 1e-12);
        assert_eq!(report["unpricedCalls"], 2);
        assert_eq!(report["projects"][0]["name"], "Beta");
        assert_eq!(report["projects"][1]["calls"], 3);
        assert_eq!(report["projects"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn month_window_is_one_utc_month() {
        let now = DateTime::parse_from_rfc3339("2026-12-15T10:00:00Z")
            .unwrap()
            .to_utc();
        let (start, end, label) = window(None, now).unwrap();
        assert_eq!(label, "2026-12");
        assert_eq!(start.to_rfc3339(), "2026-12-01T00:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2027-01-01T00:00:00+00:00");
        for bad in ["2026-13", "2026-1", "11-2026", "2026-11-01", ""] {
            assert!(window(Some(bad), now).is_err(), "{bad}");
        }
    }

    #[test]
    fn report_sums_by_project_and_member_most_expensive_first() {
        let (a, b, ada, bo) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        // Sandbox hours at 0.16 an hour, as a Small sandbox without Docker costs.
        let row = |title: &str, project: Uuid, member: Uuid, tokens, hours: f64| Use {
            thread: Uuid::new_v4(),
            title: title.into(),
            project: (project, if project == a { "Alpha" } else { "Beta" }.into()),
            member: (member, if member == ada { "Ada" } else { "Bo" }.into()),
            tokens,
            seconds: hours * 3600.0,
            sandbox_usd: hours * 0.16,
            running: title == "dear",
        };
        let report = report(
            "2026-11",
            &[
                row("cheap", a, ada, 1_000_000, 0.0),
                row("dear", b, bo, 0, 10.0),
                row("mid", a, bo, 0, 1.0),
            ],
            &super::super::sandbox_prices::Rates {
                charging: true,
                current: true,
                ..super::super::sandbox_prices::BUILT_IN
            },
        );
        assert_eq!(report["sandboxCharging"], true);
        assert_eq!(report["sandboxPricesCurrent"], true);
        // 0.15 + 1.6 + 0.16
        assert!(
            (report["total"]["billedUsd"].as_f64().unwrap() - 1.91).abs() < 1e-9,
            "{report}"
        );
        assert_eq!(report["total"]["sandboxSeconds"], 11 * 3600);
        assert_eq!(report["projects"][0]["name"], "Beta");
        assert!((report["projects"][1]["billedUsd"].as_f64().unwrap() - 0.31).abs() < 1e-9);
        assert_eq!(report["members"][0]["name"], "Bo");
        assert!((report["members"][0]["billedUsd"].as_f64().unwrap() - 1.76).abs() < 1e-9);
        let titles: Vec<_> = report["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].clone())
            .collect();
        assert_eq!(titles, [json!("dear"), json!("mid"), json!("cheap")]);
        assert_eq!(report["threads"][0]["memberName"], "Bo");
        assert_eq!(report["threads"][0]["running"], true);
        assert_eq!(report["threads"][1]["running"], false);
        assert_eq!(report["threadCount"], 3);
        // Not charged yet: sandbox time is estimated but off the bill, so models lead.
        let report = report_off(&[
            row("cheap", a, ada, 1_000_000, 0.0),
            row("dear", b, bo, 0, 10.0),
        ]);
        assert!((report["total"]["billedUsd"].as_f64().unwrap() - 0.15).abs() < 1e-9);
        assert!((report["total"]["sandboxUsd"].as_f64().unwrap() - 1.6).abs() < 1e-9);
        assert_eq!(report["threads"][0]["title"], "cheap");
    }

    fn report_off(uses: &[Use]) -> Value {
        report("2026-11", uses, &super::super::sandbox_prices::BUILT_IN)
    }
}
