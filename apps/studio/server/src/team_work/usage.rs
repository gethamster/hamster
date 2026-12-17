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
use studio_identity::settings::{
    Authority, Caller, Definition, Entries, Field, Resolution, SafeValue, Scope, Target, ValueKind,
    Visibility,
};

/// This month's estimated bill for Settings search: the totals and month-end projection the
/// Usage page leads with. The breakdown by project, member and thread stays on the page.
pub(crate) const SETTING: Definition = Definition {
    key: "usage/this-month",
    scope: Scope::Organization,
    page: "usage",
    label: "Usage this month",
    search_words: &[
        "usage", "cost", "costs", "bill", "billing", "spend", "spending",
    ],
    entries: Entries::One {
        kind: ValueKind::Fields {
            fields: &[
                Field {
                    name: "billed",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "month",
                    kind: ValueKind::Text { max_chars: Some(7) },
                },
                Field {
                    name: "totalUsd",
                    kind: ValueKind::Text { max_chars: None },
                },
                Field {
                    name: "modelUsd",
                    kind: ValueKind::Text { max_chars: None },
                },
                Field {
                    name: "environmentUsd",
                    kind: ValueKind::Text { max_chars: None },
                },
                Field {
                    name: "environmentCharged",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "projectedUsd",
                    kind: ValueKind::Text { max_chars: None },
                },
            ],
        },
        visibility: Visibility::Hidden,
        resolve: |state, caller| Box::pin(this_month(state, caller)),
        change: None,
    },
};

async fn this_month(state: &AppState, caller: Caller<'_>) -> AppResult<Resolution> {
    let Target::Organization(org) = caller.target else {
        return Ok(Resolution::Refused);
    };
    if let Authority::Agent(grant) = caller.authority
        && grant.org_id != org
    {
        return Ok(Resolution::Refused);
    }
    let month = match load_month(state, caller.actor(), org, None, false)
        .await
        .map_err(crate::authz::listing_failure)
    {
        Ok(month) => month,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Resolution::Refused),
        Err(error) => return Err(error),
    };
    let mut fields = BTreeMap::from([
        ("billed", SafeValue::Boolean(month.billed.is_some())),
        ("month", SafeValue::Text(month.label)),
    ]);
    if let Some((uses, rates)) = &month.billed {
        let total = total(uses, rates.charging);
        let dollars = |amount: f64| SafeValue::Text(format!("{amount:.2}"));
        fields.extend([
            ("totalUsd", dollars(total.billed)),
            ("modelUsd", dollars(total.models)),
            ("environmentUsd", dollars(total.sandbox)),
            ("environmentCharged", SafeValue::Boolean(rates.charging)),
        ]);
        if let Some(projected) = projected(total.billed, month.start, month.end, Utc::now()) {
            fields.insert("projectedUsd", dollars(projected));
        }
    }
    Ok(Resolution::NeedsPerson {
        value: SafeValue::Fields(fields),
        reason: "The breakdown by project, member and thread is in signed-in Studio.",
        url: crate::system_mcp::links::SettingsPage::OrganizationUsage
            .organization_url(state.config.origin(), org),
    })
}

/// The month-end total at this month's rate, as the Usage page projects it: none in the
/// month's first day or once the month has ended.
fn projected(
    total: f64,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<f64> {
    let elapsed = (now - start).num_milliseconds();
    if elapsed < 86_400_000 || now >= end {
        return None;
    }
    Some(total * (end - start).num_milliseconds() as f64 / elapsed as f64)
}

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
    Amounts::new(tokens, seconds, sandbox, charging).json()
}

/// Billed amounts in dollars, with the usage they price.
struct Amounts {
    billed: f64,
    models: f64,
    sandbox: f64,
    tokens: i64,
    seconds: f64,
}

impl Amounts {
    fn new(tokens: i64, seconds: f64, sandbox: f64, charging: bool) -> Self {
        let models = spend::model_price(tokens);
        Self {
            billed: models + if charging { sandbox } else { 0.0 },
            models,
            sandbox,
            tokens,
            seconds,
        }
    }

    fn json(&self) -> Value {
        json!({
            "billedUsd": self.billed,
            "modelUsd": self.models,
            "sandboxUsd": self.sandbox,
            "tokens": self.tokens,
            "sandboxSeconds": self.seconds.round() as i64,
        })
    }
}

/// The month's total over every thread.
fn total(uses: &[Use], charging: bool) -> Amounts {
    Amounts::new(
        uses.iter().map(|u| u.tokens).sum(),
        uses.iter().map(|u| u.seconds).sum(),
        uses.iter().map(|u| u.sandbox_usd).sum(),
        charging,
    )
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
        "total": total(uses, charging).json(),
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

/// Raw per-thread usage and per-allocation sandbox time loaded inside one `listing_snapshot`.
struct UsageRows {
    rows: Vec<sqlx::postgres::PgRow>,
    allocated: Vec<(Uuid, Option<String>, Option<bool>, f64)>,
}

async fn load_usage(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> AppResult<UsageRows> {
    // Prune model_call_permits and team_delivery_bindings to [start, end) BEFORE joining
    // team_work so historical months' threads are never scanned or joined to metadata tables.
    let rows = sqlx::query(
        "WITH permits AS ( \
           SELECT p.interactive_budget_id, \
             sum((p.completion->>'input_tokens')::bigint \
               + (p.completion->>'output_tokens')::bigint)::bigint AS tokens \
           FROM model_call_permits p \
           JOIN model_connections c ON c.id=p.connection_id \
           WHERE c.ownership='platform' AND p.provider_connection_id IS NULL AND NOT p.native_call \
             AND p.created_at>=$2 AND p.created_at<$3 \
           GROUP BY p.interactive_budget_id), \
         m AS ( \
           SELECT t.thread_id, sum(pm.tokens)::bigint AS tokens \
           FROM permits pm \
           JOIN model_interactive_budgets b ON b.id=pm.interactive_budget_id AND b.org_id=$1 \
           JOIN team_work t ON t.org_id=b.org_id AND t.conversation_id=b.conversation_id \
           GROUP BY t.thread_id \
           HAVING sum(pm.tokens) IS NOT NULL), \
         bindings AS ( \
           SELECT d.thread_id, \
             sum(extract(epoch FROM LEAST(COALESCE(d.revoked_at, now()), $3) \
               - GREATEST(d.created_at, $2)))::float8 AS seconds, \
             bool_or(d.revoked_at IS NULL) AS running \
           FROM team_delivery_bindings d \
           WHERE d.created_at<$3 AND COALESCE(d.revoked_at, now())>$2 \
           GROUP BY d.thread_id), \
         e AS ( \
           SELECT t.thread_id, b.seconds, b.running \
           FROM bindings b \
           JOIN team_work t ON t.thread_id=b.thread_id AND t.org_id=$1), \
         active AS ( \
           SELECT thread_id FROM m \
           UNION \
           SELECT thread_id FROM e) \
         SELECT t.thread_id, COALESCE(wt.title, 'Untitled thread') AS title, \
           t.project_id, COALESCE(p.name, 'Unknown project') AS project, \
           t.actor_id, COALESCE(u.name, 'Unknown member') AS member, \
           COALESCE(m.tokens, 0) AS tokens, COALESCE(e.seconds, 0) AS seconds, \
           COALESCE(e.running, false) AS running \
         FROM active \
         JOIN team_work t ON t.thread_id=active.thread_id AND t.org_id=$1 \
         LEFT JOIN m ON m.thread_id=t.thread_id LEFT JOIN e ON e.thread_id=t.thread_id \
         LEFT JOIN workspace_threads wt ON wt.id=t.thread_id \
         LEFT JOIN projects p ON p.id=t.project_id LEFT JOIN users u ON u.id=t.actor_id \
         WHERE m.tokens IS NOT NULL OR e.seconds IS NOT NULL",
    )
    .bind(org)
    .bind(start)
    .bind(end)
    .fetch_all(&mut *conn)
    .await?;
    // Each thread's sandbox time in the month by the size and Docker state it ran at,
    // pruned to [start, end) before joining team_work.
    let allocated = sqlx::query_as::<_, (Uuid, Option<String>, Option<bool>, f64)>(
        "WITH d_in_range AS ( \
           SELECT d.thread_id, d.sandbox_size, d.sandbox_docker, \
             sum(extract(epoch FROM LEAST(COALESCE(d.revoked_at, now()), $3) \
               - GREATEST(d.created_at, $2)))::float8 AS seconds \
           FROM team_delivery_bindings d \
           WHERE d.created_at<$3 AND COALESCE(d.revoked_at, now())>$2 \
           GROUP BY d.thread_id, d.sandbox_size, d.sandbox_docker) \
         SELECT d.thread_id, d.sandbox_size, d.sandbox_docker, d.seconds \
         FROM d_in_range d JOIN team_work t ON t.thread_id=d.thread_id \
         WHERE t.org_id=$1",
    )
    .bind(org)
    .bind(start)
    .bind(end)
    .fetch_all(&mut *conn)
    .await?;
    Ok(UsageRows { rows, allocated })
}

async fn handler(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Query(params): Query<Params>,
) -> AppResult<Json<Value>> {
    usage(&state, user.user_id, org, params.month.as_deref())
        .await
        .map(Json)
        .map_err(crate::authz::listing_failure)
}

/// One month's usage as the administrator report reads it: the decisions when asked for, and on a billed
/// instance each thread's use with the prices it was charged at.
struct Month {
    label: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    decisions: Value,
    billed: Option<(Vec<Use>, super::sandbox_prices::Rates)>,
}

async fn usage(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    month_param: Option<&str>,
) -> AppResult<Value> {
    let month = load_month(state, actor, org, month_param, true).await?;
    let Some((uses, rates)) = month.billed else {
        return Ok(json!({"billed": false, "month": month.label, "decisions": month.decisions}));
    };
    let mut report = report(&month.label, &uses, &rates);
    report["decisions"] = month.decisions;
    if let Some(page) = spend::billing_page(state) {
        report["accountSite"] = json!(page);
    }
    Ok(report)
}

async fn load_month(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    month_param: Option<&str>,
    with_decisions: bool,
) -> AppResult<Month> {
    let (start, end, label) = window(month_param, Utc::now())?;
    let billed = spend::billed(state);
    // Run every usage read inside one REPEATABLE READ READ ONLY snapshot with statement_timeout
    // so a heavy usage query can never pin a DB pool connection indefinitely.
    let (decisions, loaded) = {
        let mut tx = crate::authz::listing_snapshot(&state.pool).await?;
        state
            .authz
            .check_read_in_tx(&mut tx, actor, org, org, "manage_org")
            .await?;
        let decisions = if with_decisions {
            decisions(&mut tx, org, start, end).await?
        } else {
            Value::Null
        };
        let loaded = if billed {
            Some(load_usage(&mut tx, org, start, end).await?)
        } else {
            None
        };
        tx.commit().await?;
        (decisions, loaded)
    };
    let mut month = Month {
        label,
        start,
        end,
        decisions,
        billed: None,
    };
    let Some(UsageRows { rows, allocated }) = loaded else {
        return Ok(month);
    };
    let rates = super::sandbox_prices::current(state).await;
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
    month.billed = Some((uses, rates));
    Ok(month)
}

/// The chat bot's decision calls in the month (features/slack-and-teams-team-bots.md §11): the
/// calls that reached a decision model, their input tokens and the cost the provider reported,
/// in total and per project. A decision with no project (a direct message outside any project)
/// counts in the total only.
async fn decisions(
    conn: &mut sqlx::PgConnection,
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
    .fetch_all(&mut *conn)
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
    fn projection_matches_the_usage_page() {
        let at = |text: &str| {
            DateTime::parse_from_rfc3339(text)
                .unwrap()
                .with_timezone(&Utc)
        };
        let (start, end) = (at("2026-12-01T00:00:00Z"), at("2027-01-01T00:00:00Z"));
        assert_eq!(
            projected(10.0, start, end, at("2026-12-01T12:00:00Z")),
            None
        );
        assert_eq!(
            projected(10.0, start, end, at("2027-01-01T00:00:00Z")),
            None
        );
        let mid = projected(10.0, start, end, at("2026-12-16T12:00:00Z")).unwrap();
        assert!((mid - 20.0).abs() < 1e-9, "{mid}");
    }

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

    #[tokio::test]
    async fn postgres_usage_query_matches_legacy_and_runs_inside_listing_snapshot()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("usage_time_pruned_cte_bench", |pool| async move {
            let org = Uuid::new_v4();
            let other_org = Uuid::new_v4();
            let user_a = Uuid::new_v4();
            let user_b = Uuid::new_v4();
            let proj_a = Uuid::new_v4();
            let proj_b = Uuid::new_v4();
            let other_proj = Uuid::new_v4();
            let conn_id = Uuid::new_v4();
            let other_conn_id = Uuid::new_v4();
            let agg_budget = Uuid::new_v4();
            let other_agg_budget = Uuid::new_v4();
            let grant_id = Uuid::new_v4();
            let other_grant_id = Uuid::new_v4();

            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Acme',$2),($3,'Other',$4)")
                .bind(org)
                .bind(format!("acme-{org}"))
                .bind(other_org)
                .bind(format!("other-{other_org}"))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,'Ada'),($3,$4,'Bo')")
                .bind(user_a)
                .bind(format!("ada-{user_a}@example.com"))
                .bind(user_b)
                .bind(format!("bo-{user_b}@example.com"))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Alpha',$3),($4,$2,'Beta',$5),($6,$7,'Gamma',$8)")
                .bind(proj_a)
                .bind(org)
                .bind(format!("alpha-{proj_a}"))
                .bind(proj_b)
                .bind(format!("beta-{proj_b}"))
                .bind(other_proj)
                .bind(other_org)
                .bind(format!("gamma-{other_proj}"))
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,kind,creator_id,project_id) \
                 VALUES($1,$2,'project',$3,$1),($4,$2,'project',$3,$4),($5,$6,'project',$3,$5)",
            )
            .bind(proj_a)
            .bind(org)
            .bind(user_a)
            .bind(proj_b)
            .bind(other_proj)
            .bind(other_org)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) \
                 VALUES($1,$2,$3,$4,'c-bench','Bench',now() + interval '1 year'), \
                       ($5,$2,$6,$7,'c-other','Other',now() + interval '1 year')",
            )
            .bind(grant_id)
            .bind(user_a)
            .bind(org)
            .bind(proj_a)
            .bind(other_grant_id)
            .bind(other_org)
            .bind(other_proj)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,enrollment_id,google_subject,exchange_verified_at,inference_verified_at) \
                 VALUES($1,$2,'t-bench','anthropic.messages','platform','Platform','active','e1','g1',now(),now()), \
                       ($3,$4,'t-other','anthropic.messages','platform','Platform','active','e2','g2',now(),now())",
            )
            .bind(conn_id)
            .bind(org)
            .bind(other_conn_id)
            .bind(other_org)
            .execute(&pool)
            .await?;

            // Target month: 2026-11. Seed 2,000 historical threads across prior months + 12 active
            // threads in 2026-11 (plus 2 threads in another org in 2026-11).
            let target_start = DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z")?.to_utc();
            let target_end = DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")?.to_utc();

            sqlx::query(
                "INSERT INTO model_aggregate_budgets(id,tenant_id,org_id,window_start,deadline,max_calls,max_input_bytes,max_output_bytes) \
                 VALUES($1,'t-bench',$2,$3,$4,10000,1073741824,268435456), \
                       ($5,'t-other',$6,$3,$4,10000,1073741824,268435456)",
            )
            .bind(agg_budget)
            .bind(org)
            .bind(target_start)
            .bind(target_end)
            .bind(other_agg_budget)
            .bind(other_org)
            .execute(&pool)
            .await?;

            // Bulk seed 2,000 historical threads in prior months via a temp table so FK constraints
            // observe committed parent rows across each INSERT statement.
            let mut seed_conn = pool.acquire().await?;
            sqlx::query(
                "CREATE TEMP TABLE bench_hist AS \
                 SELECT i, gen_random_uuid() AS thread_id, gen_random_uuid() AS conv_id, \
                   gen_random_uuid() AS budget_id, \
                   ($1::timestamptz - make_interval(days => 10 + (i % 240))) AS ts \
                 FROM generate_series(1, 2000) AS i",
            )
            .bind(target_start)
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,kind,creator_id,project_id) \
                 SELECT thread_id, $1, 'thread', $2, $3 FROM bench_hist \
                 UNION ALL \
                 SELECT conv_id, $1, 'conversation', $2, $3 FROM bench_hist",
            )
            .bind(org)
            .bind(user_a)
            .bind(proj_a)
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO workspace_threads(id,title,brief) \
                 SELECT thread_id, 'Historical ' || i, 'brief' FROM bench_hist",
            )
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) \
                 SELECT conv_id, $1, thread_id, $2, $3, 'conv-op-' || i FROM bench_hist",
            )
            .bind(org)
            .bind(proj_a)
            .bind(user_a)
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) \
                 SELECT thread_id, $1, $2, conv_id, $3, $4, 'op-' || i, 'sha-' || i FROM bench_hist",
            )
            .bind(org)
            .bind(proj_a)
            .bind(user_a)
            .bind(grant_id)
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO model_interactive_budgets(id,org_id,conversation_id,max_calls,max_input_bytes,max_output_bytes,max_output_tokens,deadline,created_at) \
                 SELECT budget_id, $1, conv_id, 50, 65536, 65536, 8192, ts + interval '1 hour', ts FROM bench_hist",
            )
            .bind(org)
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_id,connection_revision,provider,model_id,request_hash,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,created_at,completion) \
                 SELECT $1, gen_random_uuid(), 't-bench', $2, $3, conv_id, 's-' || i, '{}'::jsonb, budget_id, $4, 1, 'anthropic.messages', 'claude-sonnet', repeat('a', 64), md5(gen_random_uuid()::text) || md5(gen_random_uuid()::text), ts + interval '1 hour', ts + interval '1 hour', 1024, 1024, 4096, ts, '{\"input_tokens\": 1200, \"output_tokens\": 800}'::jsonb \
                 FROM bench_hist",
            )
            .bind(agg_budget)
            .bind(org)
            .bind(user_a)
            .bind(conn_id)
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO team_delivery_environments(thread_id,provider,phase,generation) \
                 SELECT thread_id, 'openshell', 'suspended', 1 FROM bench_hist",
            )
            .execute(&mut *seed_conn)
            .await?;
            sqlx::query(
                "INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,state,created_at,revoked_at,sandbox_size,sandbox_docker) \
                 SELECT gen_random_uuid(), thread_id, 1, 'sb-' || i, 'sb-' || i, 'http://local/' || i, 'revoked', ts, ts + interval '30 minutes', 'small', false \
                 FROM bench_hist",
            )
            .execute(&mut *seed_conn)
            .await?;
            drop(seed_conn);

            // Seed 12 active threads in 2026-11 covering: tokens+sandbox, tokens-only,
            // sandbox-only, null-completion permit (must be excluded), and another org (excluded).
            for i in 0..12 {
                let thread_id = Uuid::new_v4();
                let conv_id = Uuid::new_v4();
                let budget_id = Uuid::new_v4();
                let (o, p, u, c_id, a_id, g_id, tenant) = if i < 10 {
                    (
                        org,
                        if i % 2 == 0 { proj_a } else { proj_b },
                        if i % 3 == 0 { user_a } else { user_b },
                        conn_id,
                        agg_budget,
                        grant_id,
                        "t-bench",
                    )
                } else {
                    (other_org, other_proj, user_a, other_conn_id, other_agg_budget, other_grant_id, "t-other")
                };
                sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id,project_id) VALUES($1,$2,'thread',$3,$4),($5,$2,'conversation',$3,$4)")
                    .bind(thread_id).bind(o).bind(u).bind(p).bind(conv_id).execute(&pool).await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'brief')")
                    .bind(thread_id).bind(format!("Active {i}")).execute(&pool).await?;
                sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
                    .bind(conv_id).bind(o).bind(thread_id).bind(p).bind(u).bind(format!("ac-act-{i}")).execute(&pool).await?;
                sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
                    .bind(thread_id).bind(o).bind(p).bind(conv_id).bind(u).bind(g_id).bind(format!("act-{i}")).bind(format!("asha-{i}")).execute(&pool).await?;
                let ts = target_start + chrono::Duration::days(1 + i as i64);
                sqlx::query("INSERT INTO model_interactive_budgets(id,org_id,conversation_id,max_calls,max_input_bytes,max_output_bytes,max_output_tokens,deadline,created_at) VALUES($1,$2,$3,50,65536,65536,8192,$4,$5)")
                    .bind(budget_id).bind(o).bind(conv_id).bind(ts + chrono::Duration::hours(1)).bind(ts).execute(&pool).await?;
                if i != 5 {
                    // i == 9 has NULL completion and no binding -> must be excluded in both queries!
                    let completion = if i == 9 {
                        None
                    } else {
                        Some(json!({"input_tokens": 1000 * (i + 1), "output_tokens": 500 * (i + 1)}))
                    };
                    sqlx::query("INSERT INTO model_call_permits(aggregate_budget_id,call_id,tenant_id,org_id,actor_id,conversation_id,session_id,scope,interactive_budget_id,connection_id,connection_revision,provider,model_id,request_hash,permit_hash,permit_expires_at,deadline,input_reserved,output_reserved,max_output_tokens,created_at,completion) VALUES($1,$2,$3,$4,$5,$6,'sa','{}'::jsonb,$7,$8,1,'anthropic.messages','claude-sonnet',repeat('b',64),md5(gen_random_uuid()::text)||md5(gen_random_uuid()::text),$9,$9,1024,1024,4096,$10,$11)")
                        .bind(a_id).bind(Uuid::new_v4()).bind(tenant).bind(o).bind(u).bind(conv_id).bind(budget_id).bind(c_id).bind(ts + chrono::Duration::hours(1)).bind(ts).bind(completion).execute(&pool).await?;
                }
                if !(6..10).contains(&i) {
                    let revoked = if i == 0 { None } else { Some(ts + chrono::Duration::hours(2)) };
                    let state = if revoked.is_none() { "active" } else { "revoked" };
                    let phase = if revoked.is_none() { "active" } else { "suspended" };
                    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation) VALUES($1,'openshell',$2,1)")
                        .bind(thread_id).bind(phase).execute(&pool).await?;
                    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,state,created_at,revoked_at,sandbox_size,sandbox_docker) VALUES($1,$2,1,$3,$3,'http://local/a',$4,$5,$6,'medium',true)")
                        .bind(Uuid::new_v4()).bind(thread_id).bind(format!("sba-{i}")).bind(state).bind(ts).bind(revoked).execute(&pool).await?;
                }
            }
            sqlx::query("ANALYZE team_work, model_interactive_budgets, model_call_permits, team_delivery_bindings")
                .execute(&pool)
                .await?;

            let legacy_sql =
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
                 WHERE m.tokens IS NOT NULL OR e.seconds IS NOT NULL";

            type NormalizedUsageRow = (Uuid, String, Uuid, String, Uuid, String, i64, i64, bool);
            let normalize = |rows: Vec<sqlx::postgres::PgRow>| {
                let mut out: Vec<NormalizedUsageRow> = rows
                    .into_iter()
                    .map(|r| {
                        (
                            r.get("thread_id"),
                            r.get("title"),
                            r.get("project_id"),
                            r.get("project"),
                            r.get("actor_id"),
                            r.get("member"),
                            r.get("tokens"),
                            r.get::<f64, _>("seconds").round() as i64,
                            r.get("running"),
                        )
                    })
                    .collect();
                out.sort_by_key(|r| r.0);
                out
            };

            let mut legacy_times = Vec::new();
            let mut new_times = Vec::new();
            let mut legacy_norm = Vec::new();
            let mut new_norm = Vec::new();
            for _ in 0..5 {
                let t0 = std::time::Instant::now();
                let leg = sqlx::query(legacy_sql)
                    .bind(org)
                    .bind(target_start)
                    .bind(target_end)
                    .fetch_all(&pool)
                    .await?;
                legacy_times.push(t0.elapsed().as_secs_f64() * 1000.0);
                legacy_norm = normalize(leg);

                let t1 = std::time::Instant::now();
                let mut tx = crate::authz::listing_snapshot(&pool).await?;
                let loaded = load_usage(&mut tx, org, target_start, target_end).await?;
                tx.commit().await?;
                new_times.push(t1.elapsed().as_secs_f64() * 1000.0);
                new_norm = normalize(loaded.rows);
            }
            assert_eq!(
                new_norm, legacy_norm,
                "refactored time-pruned usage CTE must match legacy query output 100%"
            );
            // 9 active threads for `org` (0..9 excluding i==9 with null completion & no binding).
            assert_eq!(new_norm.len(), 9);
            legacy_times.sort_by(f64::total_cmp);
            new_times.sort_by(f64::total_cmp);
            eprintln!(
                "USAGE_PG17_BENCH: legacy_median_ms={:.3} new_median_ms={:.3} rows={}",
                legacy_times[2],
                new_times[2],
                new_norm.len()
            );
            Ok(())
        })
        .await
    }
}
