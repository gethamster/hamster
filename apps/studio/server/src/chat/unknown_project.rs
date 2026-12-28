//! A message that names a project the speaker cannot find: the project does not exist or the
//! speaker cannot read it. The work goes to the closest readable project and the reply says so.
//! Only projects the speaker can read are ever passed in, so an unreadable name is never listed.

use serde_json::{Value, json};

use super::project_routing::ProjectCandidate;

/// Most projects offered when starting work needs a suggestion.
const MAX_OPTIONS: usize = 3;

/// The longest project name taken from a message.
const MAX_NAME_CHARS: usize = 40;

/// A project name the message used that matches no readable project, with the readable
/// projects by closeness, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnknownProject {
    pub name: String,
    pub options: Vec<String>,
}

impl UnknownProject {
    /// The closest readable project, the one the work goes to.
    pub(crate) fn closest(&self) -> &str {
        &self.options[0]
    }

    /// The one-line note the reply opens with.
    pub(crate) fn note(&self) -> String {
        format!(
            "There is no project called {}, so I used {}.",
            self.name,
            self.closest()
        )
    }

    /// The chat fact the model reads: the name, the project to use and the note to say.
    pub(crate) fn to_chat_value(&self) -> Value {
        let options: Vec<&String> = self.options.iter().take(MAX_OPTIONS).collect();
        json!({"name": self.name, "closest": self.closest(), "note": self.note(), "options": options})
    }
}

/// The unknown project `text` names, or `None` when it names none or names a readable one
/// (by name or slug, in any case).
pub(crate) fn unknown_project(text: &str, readable: &[ProjectCandidate]) -> Option<UnknownProject> {
    let name = named_project(text)?;
    let lower = name.to_lowercase();
    if readable
        .iter()
        .any(|p| p.name.trim().to_lowercase() == lower || p.slug.trim().to_lowercase() == lower)
    {
        return None;
    }
    if readable.is_empty() {
        return None;
    }
    let mut ranked: Vec<(f64, &str)> = readable
        .iter()
        .map(|p| (similarity(&lower, &p.name.to_lowercase()), p.name.trim()))
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    Some(UnknownProject {
        name,
        options: ranked.into_iter().map(|(_, n)| n.to_string()).collect(),
    })
}

/// The name after "project", "project called" or "project named": the first word, then each
/// following word that starts with a capital letter or digit. `None` when no project is named.
/// A name never runs over a line break.
fn named_project(text: &str) -> Option<String> {
    text.lines().find_map(named_project_in_line)
}

fn named_project_in_line(line: &str) -> Option<String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        if !word
            .trim_matches(|c: char| !c.is_alphanumeric())
            .eq_ignore_ascii_case("project")
            // The next word starts a new sentence, so it is not this project's name.
            || word
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .contains(['.', '!', '?', '…', '？'])
        {
            continue;
        }
        let mut rest = &words[i + 1..];
        let labelled = matches!(
            rest.first().map(|w| w.to_lowercase()).as_deref(),
            Some("called" | "named")
        );
        if labelled {
            rest = &rest[1..];
        }
        let mut name: Vec<&str> = Vec::new();
        for (n, w) in rest.iter().enumerate() {
            // Slack writes a mention as `<@U0ABC>`. A person can type `<Foundry>`.
            let start = w.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '<');
            if ["<@", "<#", "<!"].iter().any(|e| start.starts_with(e)) {
                break;
            }
            let clean = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
            if clean
                .chars()
                .any(|c| !(c.is_alphanumeric() || c == '-' || c == '_'))
            {
                break;
            }
            let starts_ok = clean
                .chars()
                .next()
                .is_some_and(|c| c.is_uppercase() || c.is_numeric());
            if clean.is_empty() || !(starts_ok || (n == 0 && labelled)) {
                break;
            }
            name.push(clean);
            if w.ends_with(['.', ',', ';', ':', '!', '?', '…', '？']) {
                break;
            }
        }
        if !name.is_empty() {
            let joined: String = name.join(" ").chars().take(MAX_NAME_CHARS).collect();
            return Some(joined.trim().to_string());
        }
    }
    None
}

/// Dice coefficient over character pairs, 1.0 for equal text; a name that contains the other
/// scores at least 0.9.
fn similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if !a.is_empty() && !b.is_empty() && (a.contains(b) || b.contains(a)) {
        return 0.9;
    }
    let pairs = |s: &str| -> Vec<(char, char)> {
        let chars: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
        chars.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (pa, mut pb) = (pairs(a), pairs(b));
    if pa.is_empty() || pb.is_empty() {
        return 0.0;
    }
    let total = (pa.len() + pb.len()) as f64;
    let mut shared = 0usize;
    for pair in &pa {
        if let Some(at) = pb.iter().position(|p| p == pair) {
            pb.swap_remove(at);
            shared += 1;
        }
    }
    2.0 * shared as f64 / total
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn project(name: &str, slug: &str) -> ProjectCandidate {
        ProjectCandidate {
            id: Uuid::new_v4(),
            name: name.into(),
            slug: slug.into(),
            description: None,
            repositories: Vec::new(),
            recent_threads: Vec::new(),
        }
    }

    fn readable() -> Vec<ProjectCandidate> {
        vec![
            project("System", "system"),
            project("Platform", "platform"),
            project("Platform Operations", "platform-operations"),
        ]
    }

    const ASK: &str = "help me set up telemetry for the project Foundry. I want to be alerted when there are errors";

    #[test]
    fn a_name_that_matches_no_project_uses_the_closest_and_says_so() {
        let unknown = unknown_project(ASK, &readable()).expect("unknown");
        assert_eq!(unknown.name, "Foundry");
        assert_eq!(unknown.options.len(), 3);
        assert_eq!(
            unknown.note(),
            format!(
                "There is no project called Foundry, so I used {}.",
                unknown.closest()
            )
        );
        let close = unknown_project("open a thread in the project Platfrm", &readable()).unwrap();
        assert_eq!(close.closest(), "Platform");
        assert_eq!(close.to_chat_value()["closest"], "Platform");
        let options = close.to_chat_value()["options"].as_array().unwrap().clone();
        assert!(options.len() <= 3 && options[0] == "Platform");
        let longer = unknown_project("alerts for the project Platform Ops", &readable()).unwrap();
        assert!(longer.closest().starts_with("Platform"));
    }

    #[test]
    fn an_exact_name_or_slug_is_known_in_any_case() {
        let projects = readable();
        assert!(
            unknown_project(
                "alerts for the project Platform Operations please",
                &projects
            )
            .is_none()
        );
        assert!(unknown_project("alerts for the project system.", &projects).is_none());
        assert!(unknown_project("alerts for the project platform-operations", &projects).is_none());
    }

    #[test]
    fn a_follow_up_in_a_thread_that_named_no_project_is_never_flagged() {
        // The thread already uses the project chosen for it; a plain follow-up neither names
        // an unknown project nor counts as naming another readable one.
        assert!(unknown_project("you back?", &readable()).is_none());
        assert!(unknown_project("thanks, now add a Slack alert", &readable()).is_none());
    }

    #[test]
    fn a_message_that_names_no_project_asks_nothing() {
        assert!(unknown_project("any decisions waiting on me?", &readable()).is_none());
        assert!(unknown_project("this project is slow today", &readable()).is_none());
    }

    #[test]
    fn a_project_the_speaker_cannot_read_is_never_offered() {
        // "Secret" exists but is not in the readable list: it is unknown and not listed.
        let unknown =
            unknown_project("set up alerts in the project called Secret", &readable()).unwrap();
        assert_eq!(unknown.name, "Secret");
        assert!(!unknown.options.iter().any(|o| o == "Secret"));
        assert!(
            !unknown.to_chat_value()["options"]
                .to_string()
                .contains("Secret")
        );
    }

    #[test]
    fn the_sentence_after_project_is_not_its_name() {
        for text in [
            "What changed in this project? Titles only.",
            "Look at this project. Titles only.",
            "I love this project! Titles only.",
            "What changed (in this project?) Titles only.",
        ] {
            assert_eq!(unknown_project(text, &readable()), None, "{text}");
        }
        // A name later in the message still counts, and so does one after a colon.
        assert_eq!(
            named_project("What changed in this project? Use the project Foundry.").as_deref(),
            Some("Foundry")
        );
        for text in [
            "Project: Foundry",
            "!Project Foundry",
            "...Project: Foundry",
            "(project Foundry)",
        ] {
            assert_eq!(named_project(text).as_deref(), Some("Foundry"), "{text}");
        }
    }

    #[test]
    fn a_line_break_ends_a_project_name() {
        for text in [
            "What changed in this project\nTitles only",
            "What changed in this project\r\nTitles only",
            "Look at the project called\nTitles only",
        ] {
            assert_eq!(named_project(text), None, "{text:?}");
        }
        for text in [
            "Alerts for the project Foundry\nTitles only",
            "What changed in this project\nUse the project Foundry",
        ] {
            assert_eq!(named_project(text).as_deref(), Some("Foundry"), "{text:?}");
        }
    }

    /// The message text as it arrives from Slack, where a typed `<` comes as `&lt;`.
    fn from_slack(text: &str) -> String {
        let event = json!({"type": "app_mention", "user": "U1", "channel": "C1", "ts": "1.1",
            "text": format!("<@UBOT> {text}")});
        let message = crate::chat::slack::message(&json!({"event": event}), "UBOT");
        message.expect("a message").text
    }

    #[test]
    fn a_mention_is_not_a_project_name() {
        for text in [
            "Who owns this project <@U0ABC>",
            "Who owns this project (<@U0ABC>)",
            "Who owns this project <@U0ABC|Jo Smith>",
            "Post about this project <#C0ABC|general>",
            "Tell the project called <!here>",
            "Look at this project <https://example.com/a|Titles>",
        ] {
            assert_eq!(named_project(&from_slack(text)), None, "{text}");
        }
        for text in [
            "Alerts for the project Red Team <@U0ABC>",
            "Alerts for the project Red Team <https://example.com|Titles>",
            "<@U0ABC> alerts for the project Red Team",
        ] {
            let name = named_project(&from_slack(text));
            assert_eq!(name.as_deref(), Some("Red Team"), "{text}");
        }
    }

    #[test]
    fn a_name_typed_in_angle_brackets_is_still_a_project_name() {
        for (text, name) in [
            ("Look at the project &lt;Platfrm&gt;", "Platfrm"),
            ("Look at the project named &lt;Platfrm&gt;", "Platfrm"),
            ("Look at the project &lt;Red Team&gt; <@U0ABC>", "Red Team"),
        ] {
            let found = unknown_project(&from_slack(text), &readable()).expect(text);
            assert_eq!(found.name, name, "{text}");
        }
    }

    #[test]
    fn an_ellipsis_or_a_full_width_question_mark_ends_a_project_name() {
        for text in [
            "Look at this project… Titles only",
            "What changed in this project？ Titles only",
        ] {
            assert_eq!(named_project(text), None, "{text}");
        }
        for text in [
            "…project Foundry",
            "Alerts for the project Foundry… Titles only",
            "Alerts for the project Foundry？ Titles only",
        ] {
            assert_eq!(named_project(text).as_deref(), Some("Foundry"), "{text}");
        }
    }

    #[test]
    fn a_multi_word_name_stops_at_the_next_lowercase_word() {
        assert_eq!(
            named_project("for the project Red Team Tools and alert me").as_deref(),
            Some("Red Team Tools")
        );
        assert_eq!(
            named_project("the project named foundry, thanks").as_deref(),
            Some("foundry")
        );
        // A name with markup characters is not taken, so it cannot reach the model's context.
        assert_eq!(named_project("the project Foo<studio>bar").as_deref(), None);
    }
}
