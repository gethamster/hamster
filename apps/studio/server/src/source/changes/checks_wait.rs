//! What a GitHub change waits for when only its checks stop the merge: the checks by name, with
//! GitHub's own reason for a failure. The words are written once, here, for the change review,
//! the thread, Slack and agent cards. They never decide: `blocks_approval` does.
use super::*;
use tokio::sync::OnceCell;

/// Names in a label, and in a full sentence. The review lists every check.
const LABEL_NAMES: usize = 2;
const SENTENCE_NAMES: usize = 5;
const NAME_CHARS: usize = 60;
const REASON_CHARS: usize = 120;
/// GitHub changes whose checks one list read looks up, and how long it waits for them.
const LISTED: usize = 10;
const LIST_READ: std::time::Duration = std::time::Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChecksWait {
    /// `failed` or `pending`.
    state: String,
    /// The state in a few words: "Checks failed", or "Waiting for build".
    label: String,
    /// The failed checks with their reasons; empty while checks run, when the label names them.
    detail: String,
    /// The change's blocker.
    pub(super) message: String,
    /// The reader can approve and merge once the checks pass.
    pub(super) can_approve: bool,
}

/// One line of another service's text, cut to `max` characters.
fn line(value: &Value, max: usize) -> Option<String> {
    let text = value
        .as_str()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.trim_end_matches('.');
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= max {
        return Some(text.to_owned());
    }
    let cut: String = text.chars().take(max - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// "a", "a and b", "a, b and 3 more".
fn named(names: &[String], max: usize) -> String {
    let more = names.len().saturating_sub(max);
    let mut shown: Vec<String> = names.iter().take(max).cloned().collect();
    if more > 0 {
        shown.push(format!("{more} more"));
    }
    match shown.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

/// Why GitHub says a finished check run did not pass: its own title, else what ended it.
pub(super) fn run_reason(run: &Value) -> Option<String> {
    line(&run["output"]["title"], REASON_CHARS).or_else(|| {
        match run["conclusion"].as_str()? {
            "timed_out" => Some("Timed out"),
            "cancelled" => Some("Cancelled"),
            "action_required" => Some("Action required"),
            "startup_failure" => Some("Did not start"),
            "stale" => Some("Out of date"),
            _ => None,
        }
        .map(str::to_owned)
    })
}

/// Why a commit status failed: the description its service gave.
pub(super) fn status_reason(status: &Value) -> Option<String> {
    line(&status["description"], REASON_CHARS)
}

/// What `checks` (`evaluate_checks`) leave the change waiting for: the failed ones when any
/// failed, else the ones still running, else nothing.
pub(super) fn of(checks: &[Value]) -> Option<ChecksWait> {
    let names = |state: &str, reasons: bool| {
        let mut names: Vec<String> = Vec::new();
        for check in checks.iter().filter(|check| check["state"] == state) {
            let name = line(&check["name"], NAME_CHARS).unwrap_or_else(|| "Unnamed check".into());
            let name = match check["reason"].as_str().filter(|_| reasons) {
                Some(reason) => format!("{name} ({reason})"),
                None => name,
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    };
    const AFTER: &str = "The change can merge after all checks pass.";
    let failed = names("failed", true);
    if !failed.is_empty() {
        let detail = named(&failed, SENTENCE_NAMES);
        return Some(ChecksWait {
            state: "failed".into(),
            label: "Checks failed".into(),
            message: format!("Checks failed: {detail}. {AFTER}"),
            detail,
            can_approve: true,
        });
    }
    let pending = names("pending", false);
    (!pending.is_empty()).then(|| ChecksWait {
        state: "pending".into(),
        label: format!("Waiting for {}", named(&pending, LABEL_NAMES)),
        detail: String::new(),
        message: format!("Waiting for {}. {AFTER}", named(&pending, SENTENCE_NAMES)),
        can_approve: true,
    })
}

/// Reads the checks of the open GitHub changes in `listed` (`changes_as_member`), which a list
/// does not carry, so a list never offers to merge a change its checks stop. A change whose
/// checks can't be read in time keeps what the list says; approving reads them again.
/// ponytail: the first `LISTED` changes only; keep check results in the database if lists grow.
pub(crate) async fn read_listed(state: &AppState, grant: &Grant, listed: &mut Value) {
    let Some(changes) = listed["changes"].as_array_mut() else {
        return;
    };
    let heads: Vec<(String, i64, u64, String)> = changes
        .iter()
        .filter(|change| change["state"] == "pending")
        .filter_map(|change| {
            let id = change["id"].as_str()?;
            let Ok(ChangeId::Github(repository, number)) = ChangeId::parse(id) else {
                return None;
            };
            let head = change["headSha"].as_str()?.to_owned();
            Some((id.to_owned(), repository, number, head))
        })
        .take(LISTED)
        .collect();
    if heads.is_empty() {
        return;
    }
    let Ok(member) = crate::member_state(state).await else {
        return;
    };
    let readers: HashMap<i64, OnceCell<github::ListedReader>> = heads
        .iter()
        .map(|(_, repository, ..)| (*repository, OnceCell::new()))
        .collect();
    let mut reads = stream::iter(heads)
        .map(|(id, repository, number, head)| {
            let (member, reader) = (&member, &readers[&repository]);
            async move {
                let read = async {
                    reader
                        .get_or_try_init(|| {
                            github::ListedReader::open(
                                member,
                                grant.org_id,
                                grant.project_id,
                                repository,
                            )
                        })
                        .await?
                        .read(&member.pool, number, &head)
                        .await
                }
                .await;
                (id, read)
            }
        })
        .buffer_unordered(LISTED);
    let deadline = tokio::time::Instant::now() + LIST_READ;
    loop {
        let (id, read) = match tokio::time::timeout_at(deadline, reads.next()).await {
            Ok(Some(read)) => read,
            Ok(None) => break,
            Err(_) => {
                tracing::info!("Some listed changes' checks could not be read in time");
                break;
            }
        };
        match read {
            Ok((wait, blockers)) => {
                if let Some(change) = changes.iter_mut().find(|change| change["id"] == id) {
                    stop(change, wait, blockers);
                }
            }
            Err(error) => {
                tracing::info!(change = %id, %error, "A listed change's checks could not be read");
            }
        }
    }
}

/// Puts what a listed change's checks say on it, as `apply_pr_details` does for one change: a
/// more specific blocker leads, and then the change waits for more than its checks.
fn stop(change: &mut Value, wait: Option<ChecksWait>, blockers: Vec<String>) {
    let mut all: Vec<Value> = change["blockers"].as_array().cloned().unwrap_or_default();
    all.extend(blockers.into_iter().map(Value::from));
    if let Some(mut wait) = wait {
        let only = all.is_empty();
        all.push(json!(wait.message));
        // The list already says whether this reader may approve.
        wait.can_approve = change["canApprove"] == true;
        if only {
            change["checksWait"] = json!(wait);
        }
    }
    if !all.is_empty() {
        change["canApprove"] = json!(false);
    }
    change["blockers"] = json!(all);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, state: &str, reason: Option<&str>) -> Value {
        json!({"name": name, "state": state, "reason": reason})
    }

    #[test]
    fn a_listed_change_is_stopped_by_its_checks_unless_something_else_stops_it() {
        let wait = || of(&[check("build", "failed", None)]);
        let row = |approve: bool, blockers: Value| json!({"canApprove":approve,"blockers":blockers,"checksWait":null});
        let mut mine = row(true, json!([]));
        stop(&mut mine, wait(), vec![]);
        assert_eq!(mine["checksWait"]["label"], "Checks failed");
        assert_eq!(mine["checksWait"]["canApprove"], true);
        assert_eq!(mine["canApprove"], false);
        let mut reader = row(false, json!([]));
        stop(&mut reader, wait(), vec![]);
        assert_eq!(reader["checksWait"]["canApprove"], false);
        let mut conflict = row(false, json!(["Resolve the merge conflict"]));
        stop(&mut conflict, wait(), vec![]);
        assert!(conflict["checksWait"].is_null());
        assert_eq!(conflict["blockers"][0], "Resolve the merge conflict");
        let mut passed = row(true, json!([]));
        stop(&mut passed, None, vec![]);
        assert_eq!(passed, row(true, json!([])));
    }

    #[test]
    fn failed_checks_lead_with_their_reason_and_pending_ones_are_waited_for() {
        let blocked = check("Vercel – noodler", "failed", Some("Deployment was blocked"));
        let one = of(&[check("test", "passed", None), blocked.clone()]).unwrap();
        assert_eq!(one.label, "Checks failed");
        assert_eq!(one.detail, "Vercel – noodler (Deployment was blocked)");
        assert_eq!(
            one.message,
            "Checks failed: Vercel – noodler (Deployment was blocked). The change can merge after all checks pass."
        );
        // Failed checks lead, whatever still runs.
        let mixed = of(&[
            check("lint", "pending", None),
            blocked,
            check("e2e", "failed", None),
        ]);
        let mixed = mixed.unwrap();
        assert_eq!(mixed.state, "failed");
        assert_eq!(
            mixed.detail,
            "Vercel – noodler (Deployment was blocked) and e2e"
        );
        let waits = of(&[check("build", "pending", None)]).unwrap();
        assert_eq!(
            (waits.state.as_str(), waits.label.as_str()),
            ("pending", "Waiting for build")
        );
        assert!(!waits.message.contains("failed"));
        assert_eq!(of(&[check("test", "passed", None)]), None);
        assert_eq!(of(&[]), None);
    }

    #[test]
    fn many_names_and_long_reasons_stay_short() {
        let many: Vec<Value> = (0..8)
            .map(|n| check(&format!("job {n}"), "pending", None))
            .collect();
        let waits = of(&many).unwrap();
        assert_eq!(waits.label, "Waiting for job 0, job 1 and 6 more");
        assert!(
            waits.message.contains("job 4 and 3 more."),
            "{}",
            waits.message
        );
        // The same check reported twice is named once.
        let twice = of(&[check("ci", "pending", None), check("ci", "pending", None)]).unwrap();
        assert_eq!(twice.label, "Waiting for ci");
        let long = status_reason(&json!({"description": format!("one\n two {}", "x".repeat(200))}));
        let long = long.unwrap();
        assert!(long.starts_with("one two x") && long.ends_with('…'));
        assert_eq!(long.chars().count(), REASON_CHARS);
    }

    #[test]
    fn a_check_run_says_its_title_or_how_it_ended() {
        let run = |conclusion: &str, title: Value| {
            run_reason(&json!({"conclusion": conclusion, "output": {"title": title}}))
        };
        assert_eq!(
            run("failure", json!("2 tests failed.")).as_deref(),
            Some("2 tests failed")
        );
        assert_eq!(run("timed_out", Value::Null).as_deref(), Some("Timed out"));
        assert_eq!(run("failure", Value::Null), None);
    }
}
