//! A completed thread's Before / After on its pull request. Studio adds it as the GitHub
//! App, because GitHub's attachment upload (`gh --attach`) accepts no third-party App token:
//! the PNGs go to `refs/system/screenshots/<thread>` in the repository, and one marked
//! section of the pull request's description shows them from there.
use super::*;
use crate::github::app::GitHubApp;

const START: &str = "<!-- system:screenshots -->";
const END: &str = "<!-- /system:screenshots -->";

/// After `team.complete`: adds the thread's newest screenshots to the pull request its
/// summary names. Nothing to add, or no GitHub App, is a quiet no-op; a failure is logged and
/// never touches the completion.
pub(in crate::team_work) async fn publish(state: AppState, org: Uuid, thread: Uuid) {
    if let Err(error) = add(&state, org, thread).await {
        tracing::warn!(%thread, ?error, "Studio could not add the thread's screenshots to its pull request");
    }
}

async fn add(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<()> {
    let Some(app) = GitHubApp::get() else {
        return Ok(());
    };
    let summary: Option<String> = sqlx::query_scalar(
        "SELECT progress FROM team_work WHERE thread_id=$1 AND org_id=$2 AND state='completed'",
    )
    .bind(thread)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let Some(summary) = summary else {
        return Ok(());
    };
    let repositories: Vec<(i64, i64, String)> = sqlx::query_as("SELECT p.installation_id,p.repository_id,p.full_name FROM project_repositories p JOIN resources t ON t.project_id=p.project_id AND t.org_id=p.org_id WHERE t.id=$1 AND t.org_id=$2")
        .bind(thread).bind(org).fetch_all(&state.pool).await?;
    let names: Vec<String> = repositories
        .iter()
        .map(|(_, _, name)| name.clone())
        .collect();
    let Some((full_name, number)) = super::super::completion::pull_request(&summary, &names)
        .as_deref()
        .and_then(pull_request_number)
    else {
        return Ok(());
    };
    let Some((installation, repository, _)) = repositories
        .iter()
        .find(|(_, _, name)| name.eq_ignore_ascii_case(&full_name))
    else {
        return Ok(());
    };
    let shots = newest(state, org, thread).await?;
    if shots.is_empty() {
        return Ok(());
    }
    let (installation, repository) = (*installation as u64, *repository as u64);
    let token = app
        .pull_request_token(installation, repository)
        .await?
        .token;
    let pull = app.pull_request(&token, &full_name, number).await?;
    // Only the thread's own pull request, from its branch in this repository: the summary is
    // the agent's text, and names nothing Studio would otherwise change.
    if pull.head_repository != repository || !thread_branch(&pull.head_ref, thread) {
        tracing::warn!(%thread, number, "The pull request the thread names isn't from its branch; its screenshots stay off it");
        return Ok(());
    }
    let files: Vec<(String, &[u8])> = shots
        .iter()
        .map(|(item, png)| (format!("{}.png", item["index"]), png.as_slice()))
        .collect();
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, png)| (path.as_str(), *png))
        .collect();
    let commit = app
        .store_files(
            &token,
            &full_name,
            &format!("refs/system/screenshots/{thread}"),
            &format!("Before / After screenshots of thread {thread}"),
            &files,
        )
        .await?;
    let images: Vec<(&str, String)> = shots
        .iter()
        .map(|(item, _)| {
            let shown = if item["side"] == "before" {
                "Before"
            } else {
                "After"
            };
            (
                shown,
                app.file_url(&full_name, &commit, &format!("{}.png", item["index"])),
            )
        })
        .collect();
    // The description as it is now, after the uploads, so an edit made meanwhile is kept.
    let current = app.pull_request(&token, &full_name, number).await?.body;
    let body = with_section(&current, &section(&images));
    if body != current {
        app.set_pull_request_body(&token, &full_name, number, &body)
            .await?;
    }
    Ok(())
}

/// Whether `branch` is the thread's: `system/<short thread id>-<slug>`, the id at least 7
/// hex digits from its start.
fn thread_branch(branch: &str, thread: Uuid) -> bool {
    branch
        .strip_prefix("system/")
        .map(|rest| rest.split('-').next().unwrap_or_default())
        .is_some_and(|short| short.len() >= 7 && thread.simple().to_string().starts_with(short))
}

/// `https://github.com/<owner>/<repo>/pull/<n>` as (`owner/repo`, n).
fn pull_request_number(url: &str) -> Option<(String, u64)> {
    let (name, number) = url
        .strip_prefix("https://github.com/")?
        .split_once("/pull/")?;
    Some((name.to_owned(), number.parse().ok()?))
}

/// The marked Before / After section: a table of the images, in order.
fn section(images: &[(&str, String)]) -> String {
    let head: Vec<&str> = images.iter().map(|(shown, _)| *shown).collect();
    let cells: Vec<String> = images
        .iter()
        .map(|(shown, url)| format!("![{shown}]({url})"))
        .collect();
    format!(
        "{START}\n## Before / After\n\n| {} |\n|{}\n| {} |\n{END}",
        head.join(" | "),
        " --- |".repeat(images.len()),
        cells.join(" | ")
    )
}

/// `body` with its marked section replaced by `section`, or with `section` appended.
fn with_section(body: &str, section: &str) -> String {
    if let Some(start) = body.find(START)
        && let Some(end) = body[start..].find(END)
    {
        let end = start + end + END.len();
        return format!("{}{section}{}", &body[..start], &body[end..]);
    }
    let body = body.trim_end();
    if body.is_empty() {
        section.to_owned()
    } else {
        format!("{body}\n\n{section}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_is_appended_once_then_replaced_in_place() {
        let first = section(&[
            (
                "Before",
                "https://github.com/o/r/blob/c1/before.png?raw=true".into(),
            ),
            (
                "After",
                "https://github.com/o/r/blob/c1/after.png?raw=true".into(),
            ),
        ]);
        assert_eq!(
            first,
            "<!-- system:screenshots -->\n## Before / After\n\n| Before | After |\n| --- | --- |\n| ![Before](https://github.com/o/r/blob/c1/before.png?raw=true) | ![After](https://github.com/o/r/blob/c1/after.png?raw=true) |\n<!-- /system:screenshots -->"
        );
        let body = with_section("## What changed\n\nGreen button.\n", &first);
        assert_eq!(body, format!("## What changed\n\nGreen button.\n\n{first}"));
        assert_eq!(
            with_section(&body, &first),
            body,
            "the same images change nothing"
        );
        let after = section(&[(
            "After",
            "https://github.com/o/r/blob/c2/after.png?raw=true".into(),
        )]);
        let edited = format!("{body}\n\n## Notes\n\nKept.");
        assert_eq!(
            with_section(&edited, &after),
            format!("## What changed\n\nGreen button.\n\n{after}\n\n## Notes\n\nKept."),
            "a later completion replaces only its own section"
        );
        assert_eq!(with_section("", &after), after);
    }

    #[test]
    fn only_a_github_pull_request_url_names_one() {
        assert_eq!(
            pull_request_number("https://github.com/acme/app/pull/92"),
            Some(("acme/app".into(), 92))
        );
        for url in [
            "https://github.com/acme/app/issues/92",
            "https://example.com/acme/app/pull/92",
            "https://github.com/acme/app/pull/x",
        ] {
            assert_eq!(pull_request_number(url), None, "{url}");
        }
    }

    #[test]
    fn only_the_threads_own_branch_gets_its_screenshots() {
        let thread = Uuid::parse_str("4ab24ef5-c3dd-4e44-b42d-8a34254dad5c").unwrap();
        for branch in [
            "system/4ab24ef5-green-get-started-button",
            "system/4ab24ef-green",
            "system/4ab24ef5c3dd",
        ] {
            assert!(thread_branch(branch, thread), "{branch}");
        }
        for branch in [
            "system/4ab24e-green",
            "system/5ab24ef5-green",
            "feature/4ab24ef5-green",
            "main",
        ] {
            assert!(!thread_branch(branch, thread), "{branch}");
        }
    }
}
