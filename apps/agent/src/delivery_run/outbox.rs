//! The coding session's outbox (accepted decision "A delivery sandbox reports on its thread
//! first-hand"). The session writes what goes on the thread, one JSON file per item, into
//! `/sandbox/.coding/outbox/`: a progress comment, working screenshot, lesson or proposal. It holds no
//! Hamster credential. Each time `delivery_run` wakes while the session works, and once more
//! when a turn ends, this checks each item's shape and sends it through the sandbox's own thread
//! grant, with no model call.
//!
//! - A sent item moves to `sent/`.
//! - An item that breaks a rule moves to `returned/` with the reason in its `returned` field,
//!   and the session's next turn names it so the session rewrites it.
//! - A comment that comes less than [`COMMENT_GAP`] after the previous one waits in the outbox;
//!   at completion a waiting comment moves to `superseded/`, because the completion says more.
//! - An item an older Studio does not take moves to `unsent/`; a comment then goes to the status
//!   line instead (`team.progress`), as before level 17 of studio-agent-api.
use super::{Effects, Progress};
use serde::Deserialize;
use serde_json::{Value, json};

/// The folder under `/sandbox/.coding` the session writes items into.
pub(crate) const DIR: &str = "outbox";
/// The longest comment: a few sentences (thread-writing rules).
pub(crate) const COMMENT_CHARS: usize = 600;
/// The least time between two comments, in seconds.
pub(crate) const COMMENT_GAP: i64 = 10 * 60;
const TITLE_CHARS: usize = 200;
const BODY_CHARS: usize = 20_000;
/// Items one wake reads; more wait for the next.
const ITEMS: usize = 20;

/// One file the session wrote: its name in the outbox and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub name: String,
    pub text: String,
}

/// Structured triggers a delivery sandbox lesson can declare for just-in-time matching.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LessonTriggers {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
}

/// What a file asks for, once its shape is right.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum Written {
    Comment {
        body: String,
        #[serde(default)]
        milestone: bool,
    },
    Screenshot {
        path: String,
        caption: String,
        repository: Option<std::path::PathBuf>,
    },
    Lesson {
        title: String,
        body: String,
        #[serde(default, rename = "appliesTo")]
        applies_to: Vec<String>,
        #[serde(default)]
        triggers: Option<LessonTriggers>,
    },
    Proposal {
        title: String,
        body: String,
        /// The choice is costly to undo (a migration, a new library, removing a subsystem):
        /// the session also reports blocked and waits for the answer.
        #[serde(default)]
        costly: bool,
    },
}

/// File endings a comment names only as a file path.
const EXTENSIONS: [&str; 18] = [
    "rs", "ts", "tsx", "js", "jsx", "mjs", "py", "go", "sql", "md", "json", "toml", "yaml", "yml",
    "sh", "css", "html", "lock",
];
/// Words that follow a number in a test count.
const COUNTED: [&str; 7] = [
    "test", "tests", "passing", "passed", "failing", "failed", "checks",
];

/// `word` without the punctuation around it.
fn bare(word: &str) -> &str {
    word.trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '/' | '.' | '~'))
        .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
}

fn hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A commit: 7 to 40 hex characters with a digit and a letter among them.
fn commit(word: &str) -> bool {
    (7..=40).contains(&word.len())
        && hex(word)
        && word.bytes().any(|b| b.is_ascii_digit())
        && word.bytes().any(|b| b.is_ascii_alphabetic())
}

/// An id: hex groups of 8, 4, 4, 4 and 12.
fn uuid(word: &str) -> bool {
    let groups: Vec<&str> = word.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && hex(group))
}

/// A file path: a name with a source file's ending, or two or more segments joined by `/`
/// that starts at a root, a home or a dot.
fn path(word: &str) -> bool {
    // "Node.js" and "Next.js" are names, not files.
    let named = |name: &str, ext: &str| {
        ext == "js" && !name.contains('/') && name.starts_with(|c: char| c.is_ascii_uppercase())
    };
    let ending = word.rsplit_once('.').is_some_and(|(name, ext)| {
        !name.is_empty()
            && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
            && !named(name, ext)
    });
    let rooted = ["/", "./", "../", "~/"]
        .iter()
        .any(|start| word.starts_with(start))
        && word.trim_start_matches(['.', '~', '/']).contains('/');
    ending || rooted || (word.matches('/').count() >= 2 && !word.contains("//"))
}

/// The words of `body` as these checks read them. A web address is a link, not a file path.
fn words(body: &str) -> Vec<&str> {
    body.split_whitespace()
        .filter(|word| !word.contains("://"))
        .map(bare)
        .filter(|word| !word.is_empty())
        .collect()
}

/// A path into the sandbox or the machine, never the code a developer may need named: an
/// absolute or home path with at least two segments, or anything under `.coding/`. A
/// repository-relative path (`apps/web/page.tsx`), a date (`12/17/2026`) or a list
/// (`read/write/admin`) is not one.
fn sandbox_path(word: &str) -> bool {
    let rooted = ["/", "~/"].iter().any(|start| {
        word.strip_prefix(start)
            .is_some_and(|rest| rest.split('/').filter(|s| !s.is_empty()).count() >= 2)
    });
    rooted || word.contains(".coding/")
}

/// Why `text` would show a person the sandbox's insides (an id, or a path into the sandbox
/// such as `/sandbox/.coding/restore.json`), or none when it does not. A blocked session's
/// question is held to this: people read it in Hamster and Slack and cannot open the sandbox.
pub(crate) fn internal(text: &str) -> Option<&'static str> {
    let words = words(text);
    if words.iter().any(|word| uuid(word)) {
        Some("it names an id")
    } else if words.iter().any(|word| sandbox_path(word)) {
        Some("it names a path in the sandbox")
    } else {
        None
    }
}

/// Why a comment's words do not read as a teammate's update, or none when they do.
pub(crate) fn plain(body: &str) -> Option<&'static str> {
    let words = words(body);
    if words.iter().any(|word| uuid(word)) {
        Some("it names an id")
    } else if words.iter().any(|word| commit(word)) {
        Some("it names a commit")
    } else if words.iter().any(|word| path(word)) {
        Some("it names a file path")
    } else if words.windows(2).any(|pair| {
        pair[0].bytes().all(|b| b.is_ascii_digit())
            && COUNTED.contains(&pair[1].to_ascii_lowercase().as_str())
    }) {
        Some("it gives a test count")
    } else {
        None
    }
}

/// The item in `text`, or why it is refused, in words the session can act on.
pub(crate) fn shape(text: &str) -> Result<Written, String> {
    let written: Written = serde_json::from_str(text).map_err(|error| {
        format!(
            "It is not an outbox item as the guide describes (kind comment, screenshot, lesson or proposal): {error}."
        )
    })?;
    let one_line = |title: &str| {
        let title = title.trim();
        !title.is_empty() && !title.contains(['\n', '\r']) && title.chars().count() <= TITLE_CHARS
    };
    match &written {
        Written::Screenshot {
            path,
            caption,
            repository,
        } => {
            if repository
                .as_ref()
                .is_some_and(|repo| !repo.starts_with(super::REPOSITORIES))
            {
                return Err("Set repository to the checkout path under /sandbox/repos.".into());
            }
            if !std::path::Path::new(path).is_absolute()
                || !one_line(caption)
                || caption.trim().chars().count() > 180
                || plain(caption).is_some()
            {
                return Err("Give the screenshot's absolute path and a plain caption of up to 180 characters.".into());
            }
        }
        Written::Comment { body, .. } => {
            let body = body.trim();
            if body.is_empty() || body.chars().count() > COMMENT_CHARS {
                return Err(format!(
                    "A comment is a few sentences of at most {COMMENT_CHARS} characters."
                ));
            }
            if let Some(why) = plain(body) {
                return Err(format!(
                    "The comment was not posted: {why}. Comments carry no commit hashes, file paths, ids or test counts; say what changed for people and what is next, then write it again."
                ));
            }
        }
        Written::Lesson { title, body, .. } => {
            if !one_line(title) {
                return Err(format!(
                    "The title is one line of at most {TITLE_CHARS} characters."
                ));
            }
            let body = body.trim();
            if body.is_empty() || body.chars().count() > BODY_CHARS || body.starts_with("---") {
                return Err(format!(
                    "The body is Markdown of at most {BODY_CHARS} characters, with no front matter: System writes it."
                ));
            }
            let lower = format!("{title}\n{body}").to_ascii_lowercase();
            for needle in ["/users/", "/home/", "/opt/homebrew/", "my laptop", "my mac"] {
                if lower.contains(needle) {
                    return Err(format!(
                        "The lesson was not published: it names `{needle}`. Keep shared lessons team-wide and reproducible on any checkout."
                    ));
                }
            }
            let title_lower = title.trim().to_ascii_lowercase();
            if title_lower.ends_with(": fixed")
                || title_lower.ends_with("— fixed")
                || title_lower.ends_with("(fixed)")
            {
                return Err(
                    "The lesson was not published: its title describes a bug already fixed. Put bug-fix details on the change description instead."
                        .into(),
                );
            }
        }
        Written::Proposal { title, body, .. } => {
            if !one_line(title) {
                return Err(format!(
                    "The title is one line of at most {TITLE_CHARS} characters."
                ));
            }
            let body = body.trim();
            if body.is_empty() || body.chars().count() > BODY_CHARS || body.starts_with("---") {
                return Err(format!(
                    "The body is Markdown of at most {BODY_CHARS} characters, with no front matter: System writes it."
                ));
            }
        }
    }
    Ok(written)
}

/// The operation an item is sent under: the same file sent again is the same write.
fn operation(item: &Item) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(format!("{}\0{}", item.name, item.text));
    format!("outbox-{}", &format!("{digest:x}")[..32])
}

/// Whether Studio refused the operation itself, as a Studio before level 17 does.
fn not_offered(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .is_some_and(|refused| refused.status == reqwest::StatusCode::FORBIDDEN)
}

/// Studio's own refusal of the item as written, which the session can fix.
fn refused(error: &anyhow::Error) -> Option<String> {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .filter(|refused| {
            matches!(
                refused.status,
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY
            )
        })
        .map(|refused| refused.message.clone())
}

/// What one pass sent and refused.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Pass {
    pub sent: usize,
    /// One line for each item returned to the session, with its reason.
    pub returned: Vec<String>,
}

/// Sends what the outbox holds. `ending`: the round completes now, so a comment that still
/// has to wait is superseded by the completion.
pub(crate) async fn send<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    ending: bool,
) -> anyhow::Result<Pass> {
    let mut pass = Pass::default();
    let mut items = effects.outbox();
    items.sort_by(|a, b| a.name.cmp(&b.name));
    let mut batch: Vec<_> = items
        .into_iter()
        .take(ITEMS)
        .map(|item| (shape(&item.text), item))
        .collect();
    // If both arrived during one wait, let the chosen milestone take the comment
    // slot. Leave screenshots and knowledge in their original order.
    if !progress.shared_milestone
        && let Some(chosen) = batch.iter().position(|(entry, _)| {
            matches!(
                entry,
                Ok(Written::Comment {
                    milestone: true,
                    ..
                })
            )
        })
        && let Some(first) = batch[..chosen]
            .iter()
            .position(|(entry, _)| matches!(entry, Ok(Written::Comment { .. })))
    {
        batch.swap(first, chosen);
    }
    for (entry, item) in batch {
        let written = match entry {
            Ok(written) => written,
            Err(reason) => {
                effects.outbox_move(&item.name, "returned", Some(&reason));
                pass.returned.push(format!("- {}: {reason}", item.name));
                continue;
            }
        };
        let now = effects.now();
        let sent = match &written {
            Written::Screenshot {
                path,
                caption,
                repository,
            } => {
                if progress.working_image.is_some() {
                    effects.outbox_move(&item.name, "superseded", None);
                    continue;
                }
                let Some(bytes) = super::png(&effects.screenshots(), std::path::Path::new(path))
                    .ok()
                    .filter(|bytes| bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
                else {
                    let reason = "Save a PNG of at most 1 MiB in the screenshots directory, then send the screenshot again.";
                    effects.outbox_move(&item.name, "returned", Some(reason));
                    pass.returned.push(format!("- {}: {reason}", item.name));
                    continue;
                };
                let sent =
                    super::media::working_image(effects, &progress.operation_id, bytes, caption)
                        .await;
                match sent {
                    Ok(id) => {
                        progress.working_image = Some(super::WorkingImage {
                            id,
                            repository: repository.clone(),
                        });
                        // Persist the association before retiring the only file that can replay it.
                        effects.save(progress)?;
                        Ok("sent")
                    }
                    Err(error) if not_offered(&error) => Ok("unsent"),
                    Err(error) => Err(error),
                }
            }
            Written::Comment { body, milestone } => {
                let waiting = progress
                    .last_comment
                    .is_some_and(|last| now - last < COMMENT_GAP);
                if waiting {
                    if ending {
                        effects.outbox_move(&item.name, "superseded", None);
                    }
                    continue;
                }
                let mut args = json!({"operationId": operation(&item), "body": body.trim()});
                let share = *milestone && !progress.shared_milestone;
                if share {
                    args["milestone"] = json!(true);
                }
                let sent = effects.comment(args).await;
                if share && sent.is_ok() {
                    progress.shared_milestone = true;
                }
                if sent.is_ok() || sent.as_ref().is_err_and(not_offered) {
                    progress.last_comment = Some(now);
                }
                match sent {
                    Err(error) if not_offered(&error) => {
                        effects.say(body.trim()).await;
                        Ok("unsent")
                    }
                    other => other.map(|_| "sent"),
                }
            }
            Written::Lesson {
                title,
                body,
                applies_to,
                triggers,
            } => {
                let mut payload = json!({
                    "operationId": operation(&item),
                    "kind": "lesson",
                    "title": title.trim(),
                    "body": body.trim(),
                });
                if !applies_to.is_empty() {
                    payload["appliesTo"] = json!(applies_to);
                }
                if let Some(t) = triggers {
                    payload["triggers"] = json!(t);
                }
                let sent = effects.knowledge(payload).await;
                match sent {
                    Ok(_) => Ok("sent"),
                    Err(error) if not_offered(&error) => Ok("unsent"),
                    Err(error) => Err(error),
                }
            }
            Written::Proposal { title, body, .. } => {
                let sent = effects
                    .knowledge(json!({"operationId": operation(&item), "kind": "proposal",
                        "title": title.trim(), "body": body.trim()}))
                    .await;
                match sent {
                    Ok(_) => {
                        if let Written::Proposal { title, costly, .. } = &written {
                            tell_requester(effects, progress, &item, title.trim(), *costly).await;
                        }
                        Ok("sent")
                    }
                    Err(error) if not_offered(&error) => Ok("unsent"),
                    Err(error) => Err(error),
                }
            }
        };
        match sent {
            Ok(folder) => {
                effects.outbox_move(&item.name, folder, None);
                pass.sent += usize::from(folder == "sent");
            }
            Err(error) => match refused(&error) {
                Some(reason) => {
                    effects.outbox_move(&item.name, "returned", Some(&reason));
                    pass.returned.push(format!("- {}: {reason}", item.name));
                }
                // Studio did not answer: the item stays, and the next wake sends it again.
                None => {
                    tracing::warn!(item = %item.name, failure = %format!("{error:#}"), "An outbox item was not sent; it is sent again at the next wake");
                }
            },
        }
    }
    Ok(pass)
}

/// Tells the member who asked for the work that a design choice went up as a proposal and
/// whether the work goes on, in a comment addressed to them. Never refused for its timing.
async fn tell_requester<E: Effects>(
    effects: &E,
    progress: &mut Progress,
    item: &Item,
    title: &str,
    costly: bool,
) {
    let next = if costly {
        "It is costly to undo, so the work waits for a decision on it."
    } else {
        "The work carries on with the recommended option; steer the thread if you want another."
    };
    let title: String = title.chars().take(300).collect();
    let body = format!(
        "A design choice is up as a proposal on this thread: \u{201c}{title}\u{201d}. {next}"
    );
    let told = effects
        .comment(json!({"operationId": format!("{}-told", operation(item)), "body": body, "notify": "requester"}))
        .await;
    match told {
        Ok(_) => progress.last_comment = Some(effects.now()),
        Err(error) if not_offered(&error) => effects.say(&body).await,
        Err(error) => {
            tracing::warn!(failure = %format!("{error:#}"), "The member was not told of the delivery's proposal");
        }
    }
}

/// The line a turn's message carries for items the session has to rewrite.
pub(crate) fn rewrite(returned: &[String]) -> Option<String> {
    (!returned.is_empty()).then(|| {
        format!(
            "These outbox items were not sent, and are in /sandbox/.coding/{DIR}/returned with the reason in their `returned` field. Write each again as a new file in /sandbox/.coding/{DIR} as the guide says, and delete the returned one:\n{}",
            returned.join("\n")
        )
    })
}

/// The JSON a returned item is kept as: what the session wrote, with the reason added.
pub(crate) fn returned_text(text: &str, reason: &str) -> String {
    let mut value: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text}));
    if !value.is_object() {
        value = json!({"text": value});
    }
    value["returned"] = json!(reason);
    serde_json::to_string_pretty(&value).unwrap_or_else(|_| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_teammate_update_passes_and_a_build_log_does_not() {
        assert_eq!(
            plain(
                "Checkout now shows the order total under the cart. Next I'm adding the free-shipping note."
            ),
            None
        );
        assert_eq!(plain("Details are at https://example.test/a/b/c.md"), None);
        assert_eq!(
            plain("Committed 3f2a9c1 with the total row."),
            Some("it names a commit")
        );
        assert_eq!(
            plain("Added the row in web/src/Cart.tsx."),
            Some("it names a file path")
        );
        assert_eq!(
            plain("Changed Cart.tsx to show it."),
            Some("it names a file path")
        );
        assert_eq!(
            plain("All green (12 passing)."),
            Some("it gives a test count")
        );
        assert_eq!(
            plain("Thread de66173e-6a86-4901-b11a-f80dafa05d36 is ready."),
            Some("it names an id")
        );
        // Words that look like hex but are words, and names that look like files.
        assert_eq!(plain("The decade-old cafe facade added a bed."), None);
        assert_eq!(
            plain("The Node.js check and/or the build, e.g. next week."),
            None
        );
    }

    #[test]
    fn a_question_naming_the_sandbox_is_internal_and_a_plain_one_is_not() {
        for internal_text in [
            "The checkouts are clean, but /sandbox/.coding/restore.json is missing.",
            "Is ~/.cargo/config.toml right?",
            "The session wrote .coding/report.json twice.",
        ] {
            assert_eq!(
                internal(internal_text),
                Some("it names a path in the sandbox"),
                "{internal_text}"
            );
        }
        assert_eq!(
            internal("Resume thread 76462f95-1dfe-420b-80c0-2a2ef23f4f32?"),
            Some("it names an id")
        );
        // Ordinary words, and the code a developer may need named, pass (Edwin's review).
        for plain in [
            "Should the shared conversation open for every linked member?",
            "See https://example.com/a/b/c for the design.",
            "Keep the Next.js page or move it?",
            "Ship it on 12/17/2026 or after the holiday?",
            "Give the role read/write/admin or read only?",
            "Show it in Slack/Hamster/Studio or Slack only?",
            "Keep apps/web/page.tsx or move it?",
            "Use /hamster dm on or the Settings page?",
        ] {
            assert_eq!(internal(plain), None, "{plain}");
        }
    }

    #[test]
    fn items_are_checked_before_they_are_sent() {
        assert_eq!(
            shape(r#"{"kind":"comment","body":"The total now shows under the cart."}"#),
            Ok(Written::Comment {
                body: "The total now shows under the cart.".into(),
                milestone: false
            })
        );
        assert!(
            shape(&format!(
                r#"{{"kind":"comment","body":"{}"}}"#,
                "a".repeat(601)
            ))
            .is_err()
        );
        assert!(shape(r#"{"kind":"comment","body":"See src/main.rs"}"#).is_err());
        assert!(shape(r#"{"kind":"note","body":"x"}"#).is_err());
        assert!(shape("not json").is_err());
        assert_eq!(
            shape(
                r#"{"kind":"proposal","title":"Keep sessions in SQLite","body":"Why.","costly":true}"#
            ),
            Ok(Written::Proposal {
                title: "Keep sessions in SQLite".into(),
                body: "Why.".into(),
                costly: true
            })
        );
        assert!(shape(r#"{"kind":"lesson","title":"Two\nlines","body":"x"}"#).is_err());
        assert!(shape(r#"{"kind":"lesson","title":"T","body":"---\ntype: lesson\n---"}"#).is_err());
    }

    #[test]
    fn a_returned_item_keeps_its_words_and_says_why() {
        let text = returned_text(r#"{"kind":"comment","body":"x"}"#, "too short");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["body"], "x");
        assert_eq!(value["returned"], "too short");
        let broken: Value = serde_json::from_str(&returned_text("oops", "not JSON")).unwrap();
        assert_eq!(broken["text"], "oops");
    }
}
