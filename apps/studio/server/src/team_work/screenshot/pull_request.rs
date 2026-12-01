//! A completed thread's walkthrough on its pull request. Studio adds it as the GitHub App,
//! because GitHub's attachment upload (`gh --attach`) accepts no third-party App token: the
//! PNGs go to `refs/system/screenshots/<thread>` in the repository, and one marked section of
//! the pull request's description shows them from there.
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
    let app = match GitHubApp::configured().await {
        Ok(app) => app,
        Err(AppError::NotConfigured(_)) => return Ok(()),
        Err(error) => return Err(error),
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
    let repositories: Vec<(Uuid, i64, String)> = sqlx::query_as("SELECT p.project_id,p.repository_id,p.full_name FROM project_repositories p JOIN resources t ON t.project_id=p.project_id AND t.org_id=p.org_id WHERE t.id=$1 AND t.org_id=$2")
        .bind(thread).bind(org).fetch_all(&state.pool).await?;
    let names: Vec<String> = repositories
        .iter()
        .map(|(_, _, name)| name.clone())
        .collect();
    let Some((full_name, number)) = super::super::completion::pull_request(&summary, &names)
        .as_deref()
        .and_then(crate::github::pull_request_number)
    else {
        return Ok(());
    };
    let Some((project, repository, _)) = repositories
        .iter()
        .find(|(_, _, name)| name.eq_ignore_ascii_case(&full_name))
    else {
        return Ok(());
    };
    let shots = newest(state, org, thread).await?;
    if shots.is_empty() {
        return Ok(());
    }
    let repository = *repository as u64;
    let grant = match crate::github::authority::Grant::load(&state.pool, org, *project, repository)
        .await
    {
        Ok(Some(grant)) => grant,
        Ok(None) => return Ok(()),
        Err(crate::error::AppError::BinderWaiting(_)) => {
            tracing::warn!(%thread, "the repository waits for its binder; its screenshots stay off the pull request");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let token = app.pull_request_token(&grant).await?.token;
    publish_walkthrough(
        state,
        &app,
        thread,
        (&full_name, repository, number),
        &token,
        shots,
    )
    .await
}

pub(super) async fn publish_walkthrough(
    state: &AppState,
    app: &GitHubApp,
    thread: Uuid,
    (full_name, repository, number): (&str, u64, u64),
    token: &str,
    shots: Vec<(Value, Vec<u8>)>,
) -> AppResult<()> {
    let pull = app.pull_request(token, full_name, number).await?;
    // Only the thread's own pull request, from its branch in this repository: the summary is
    // the agent's text, and names nothing Studio would otherwise change.
    if pull.head_repository != repository
        || !crate::team_work::delivery_branch(&pull.head_ref, thread)
    {
        tracing::warn!(%thread, number, "The pull request the thread names isn't from its branch; its screenshots stay off it");
        return Ok(());
    }
    // The walkthrough is also the change's evidence, as each item's uploader.
    let member = AppState {
        authz: std::sync::Arc::new(state.authz.across_projects()),
        ..state.clone()
    };
    super::to_change(
        &member,
        None,
        thread,
        crate::media::TargetRef::Change(format!("github:{repository}:{number}")),
        Some(&pull.head_sha),
    )
    .await;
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
            token,
            full_name,
            &format!("refs/system/screenshots/{thread}"),
            &format!("Walkthrough of thread {thread}"),
            &files,
        )
        .await?;
    let images: Vec<(Value, String)> = shots
        .into_iter()
        .map(|(item, _)| {
            let url = app.file_url(full_name, &commit, &format!("{}.png", item["index"]));
            (item, url)
        })
        .collect();
    // The description as it is now, after the uploads, so an edit made meanwhile is kept.
    let current = app.pull_request(token, full_name, number).await?.body;
    let body = with_section(&current, &section(&images));
    if body != current {
        app.set_pull_request_body(token, full_name, number, &body)
            .await?;
    }
    Ok(())
}

/// The marked Walkthrough section: each (item, image URL) in order under its caption, a
/// Before / After pair as one two-column row.
fn section(images: &[(Value, String)]) -> String {
    let shown = |(item, url): &(Value, String)| {
        let name = escaped(&super::shown(item));
        (format!("![{name}]({url})"), name)
    };
    let mut blocks = Vec::with_capacity(images.len());
    let mut rest = images;
    while let [first, more @ ..] = rest {
        rest = more;
        if first.0["side"] == "before"
            && let [second, more @ ..] = rest
            && second.0["side"] == "after"
        {
            rest = more;
            let ((before, before_name), (after, after_name)) = (shown(first), shown(second));
            blocks.push(format!(
                "| {before_name} | {after_name} |\n| --- | --- |\n| {before} | {after} |"
            ));
        } else {
            let (image, name) = shown(first);
            blocks.push(format!("{name}\n\n{image}"));
        }
    }
    format!("{START}\n## Walkthrough\n\n{}\n{END}", blocks.join("\n\n"))
}

/// Agent text as Markdown that reads as itself: no markup, link, table cell or HTML comment.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            character if character.is_ascii_punctuation() => {
                out.push('\\');
                out.push(character);
            }
            character => out.push(character),
        }
    }
    out
}

/// `body` with its marked section replaced by `section`, or with `section` appended. The
/// section is the last START and the first END after it, so a START whose END a person
/// deleted pairs with nothing and their text after it is kept.
fn with_section(body: &str, section: &str) -> String {
    if let Some(start) = body.rfind(START)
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

    fn image(index: u64, caption: &str, side: Option<&str>) -> (Value, String) {
        let mut item = json!({"index":index,"caption":caption});
        if let Some(side) = side {
            item["side"] = json!(side);
        }
        (
            item,
            format!("https://github.com/o/r/blob/c1/{index}.png?raw=true"),
        )
    }

    #[test]
    fn the_walkthrough_puts_a_pair_side_by_side_and_each_other_image_alone() {
        let walkthrough = section(&[
            image(0, "Gray button", Some("before")),
            image(1, "Green button", Some("after")),
            image(2, "On a phone", None),
            image(3, "Only the after", Some("after")),
        ]);
        assert_eq!(
            walkthrough,
            "<!-- system:screenshots -->\n## Walkthrough\n\n\
             | Before · Gray button | After · Green button |\n| --- | --- |\n\
             | ![Before · Gray button](https://github.com/o/r/blob/c1/0.png?raw=true) | ![After · Green button](https://github.com/o/r/blob/c1/1.png?raw=true) |\n\n\
             On a phone\n\n![On a phone](https://github.com/o/r/blob/c1/2.png?raw=true)\n\n\
             After · Only the after\n\n![After · Only the after](https://github.com/o/r/blob/c1/3.png?raw=true)\n\
             <!-- /system:screenshots -->"
        );
    }

    #[test]
    fn a_caption_is_text_never_markup() {
        let walkthrough = section(&[image(
            0,
            "# <img src=x onerror=1> [a](https://evil.example) | *b* & `c` <!-- /system:screenshots -->",
            None,
        )]);
        let caption = r"\# &lt;img src\=x onerror\=1&gt; \[a\]\(https\:\/\/evil\.example\) \| \*b\* &amp; \`c\` &lt;\!\-\- \/system\:screenshots \-\-&gt;";
        assert_eq!(
            walkthrough,
            format!(
                "<!-- system:screenshots -->\n## Walkthrough\n\n{caption}\n\n![{caption}](https://github.com/o/r/blob/c1/0.png?raw=true)\n<!-- /system:screenshots -->"
            )
        );
        assert_eq!(
            walkthrough.matches(END).count(),
            1,
            "a caption can't end the section"
        );
    }

    #[test]
    fn the_section_is_appended_once_then_replaced_in_place() {
        let first = section(&[
            image(0, "Gray button", Some("before")),
            image(1, "Green button", Some("after")),
        ]);
        let body = with_section("## What changed\n\nGreen button.\n", &first);
        assert_eq!(body, format!("## What changed\n\nGreen button.\n\n{first}"));
        assert_eq!(
            with_section(&body, &first),
            body,
            "the same images change nothing"
        );
        let after = section(&[image(0, "The new page", None)]);
        let edited = format!("{body}\n\n## Notes\n\nKept.");
        assert_eq!(
            with_section(&edited, &after),
            format!("## What changed\n\nGreen button.\n\n{after}\n\n## Notes\n\nKept."),
            "a later completion replaces only its own section"
        );
        assert_eq!(with_section("", &after), after);
    }

    #[test]
    fn a_section_missing_its_end_never_takes_the_person_text_after_it() {
        let first = section(&[image(0, "Gray button", None)]);
        let unclosed = format!(
            "## What changed\n\n{}\n\n## Notes\n\nKept.",
            first.strip_suffix(END).unwrap()
        );
        let after = section(&[image(0, "Green button", None)]);
        let appended = with_section(&unclosed, &after);
        assert_eq!(appended, format!("{unclosed}\n\n{after}"));
        let last = section(&[image(0, "The new page", None)]);
        assert_eq!(
            with_section(&appended, &last),
            format!("{unclosed}\n\n{last}"),
            "the next publish replaces only the well-formed section"
        );
    }

    #[test]
    fn only_a_github_pull_request_url_names_one() {
        use crate::github::pull_request_number;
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
}
