//! Line search over one exact published revision, as grep and rg search a copy of it (accepted
//! decision b97eb282, "A delivery sandbox fetches knowledge with a knowledge command"). A
//! delivery sandbox's `knowledge search` uses it instead of grep over a full copy.
//!
//! It matches each line of each readable document's whole file (front matter included, as the
//! copy has it), with the `regex` crate that rg itself uses: a literal by default, a regular
//! expression with `regex`, `ignoreCase` as rg's `-i` and `word` as rg's `-w`. Documents come in
//! path order and in pages under [`PAGE_BYTES`], so each page fits the sandbox relay's reply.
use serde::Deserialize;
use serde_json::{Value, json};

/// Most bytes of matches one page carries, well under the sandbox relay's 2 MiB reply limit
/// (`apps/agent/src/system_relay.rs` `LIMIT`) once escaped into its envelope.
pub(crate) const PAGE_BYTES: usize = 512 * 1024;
/// Most documents one page carries. Studio records each document of a result as a cited source
/// and refuses a result that cites more than 250 (`intelligence::sources`); live at 1,400
/// documents, a search matching 778 was refused whole.
pub(crate) const PAGE_DOCUMENTS: usize = 200;
/// Most matching lines shown for one document; `lineCount` still counts every one.
const LINES_PER_DOCUMENT: usize = 20;
/// Longest line shown; a longer line is cut.
const LINE_CHARS: usize = 300;
/// Longest pattern accepted.
const PATTERN_CHARS: usize = 1000;
/// Compiled size limit for a regular expression.
const REGEX_BYTES: usize = 1 << 20;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Grep {
    pub pattern: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub ignore_case: bool,
    #[serde(default)]
    pub word: bool,
    /// Only documents whose path starts with this.
    pub path: Option<String>,
    /// The previous page's `next`: continue after this path.
    pub after: Option<String>,
}

impl Grep {
    /// The matcher rg would build for the same flags, or why the pattern is refused.
    pub(crate) fn matcher(&self) -> Result<regex::Regex, String> {
        if self.pattern.is_empty() || self.pattern.chars().count() > PATTERN_CHARS {
            return Err(format!("Give a search of 1 to {PATTERN_CHARS} characters."));
        }
        let body = if self.regex {
            self.pattern.clone()
        } else {
            regex::escape(&self.pattern)
        };
        // rg -w: a non-word character or the line's edge on each side of the match.
        let body = if self.word {
            format!(r"(?:^|\W)(?:{body})(?:$|\W)")
        } else {
            body
        };
        regex::RegexBuilder::new(&body)
            .case_insensitive(self.ignore_case)
            .size_limit(REGEX_BYTES)
            .build()
            .map_err(|error| format!("The search is not a valid regular expression: {error}"))
    }
}

fn cut(line: &str) -> String {
    let mut text: String = line.chars().take(LINE_CHARS).collect();
    if line.chars().count() > LINE_CHARS {
        text.push('…');
    }
    text
}

/// One page of matches over `documents`, each `(path, content, extra)`, which need not be
/// sorted. `extra` is merged into the document's entry (its id, title and type).
pub(crate) fn page<'a>(
    input: &Grep,
    documents: impl IntoIterator<Item = (&'a str, &'a str, Value)>,
) -> Result<Value, String> {
    let matcher = input.matcher()?;
    let prefix = input.path.as_deref().map(|p| p.trim_start_matches('/'));
    let mut documents: Vec<(&str, &str, Value)> = documents
        .into_iter()
        .filter(|(path, _, _)| prefix.is_none_or(|prefix| path.starts_with(prefix)))
        .filter(|(path, _, _)| input.after.as_deref().is_none_or(|after| *path > after))
        .collect();
    documents.sort_by(|a, b| a.0.cmp(b.0));
    let mut matches = Vec::new();
    let mut bytes = 0;
    let mut next = None;
    let mut last = None;
    for (path, content, extra) in documents {
        let mut lines = Vec::new();
        let mut count = 0;
        for (number, line) in content.lines().enumerate() {
            if matcher.is_match(line) {
                count += 1;
                if lines.len() < LINES_PER_DOCUMENT {
                    lines.push(json!({"line": number + 1, "text": cut(line)}));
                }
            }
        }
        if count == 0 {
            continue;
        }
        let mut entry = json!({"path": path, "lineCount": count, "lines": lines});
        if let (Some(entry), Value::Object(extra)) = (entry.as_object_mut(), extra) {
            entry.extend(extra);
        }
        let size = entry.to_string().len();
        if matches.len() == PAGE_DOCUMENTS || (!matches.is_empty() && bytes + size > PAGE_BYTES) {
            next = last;
            break;
        }
        bytes += size;
        last = Some(path.to_owned());
        matches.push(entry);
    }
    Ok(json!({
        "documents": matches.len(),
        "matches": matches,
        "next": next,
        "complete": next.is_none(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(pattern: &str) -> Grep {
        Grep {
            pattern: pattern.into(),
            ..Grep::default()
        }
    }

    fn paths(result: &Value) -> Vec<&str> {
        result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].as_str().unwrap())
            .collect()
    }

    const DOCS: [(&str, &str); 4] = [
        (
            "lessons/b.md",
            "The relay answers 503 (callee_unreached).\nretry later",
        ),
        (
            "decisions/a.md",
            "Use `team.get` before team.source.list.\nteamget is not it",
        ),
        ("notes/c.md", "TEAM.GET in capitals\nfoo.bar and foo_bar"),
        ("notes/d.md", "nothing here"),
    ];

    fn run(input: &Grep) -> Value {
        page(input, DOCS.iter().map(|(p, c)| (*p, *c, json!({})))).unwrap()
    }

    #[test]
    fn a_literal_is_exact_case_sensitive_and_in_path_order() {
        let found = run(&search("team.get"));
        assert_eq!(paths(&found), vec!["decisions/a.md"]);
        assert_eq!(found["matches"][0]["lines"][0]["line"], 1);
        assert_eq!(found["complete"], true);
        // A dot in a literal is a dot, not any character.
        assert!(paths(&run(&search("foo.bar"))).contains(&"notes/c.md"));
        assert_eq!(paths(&run(&search("fooXbar"))), Vec::<&str>::new());
        assert_eq!(
            paths(&run(&search("(callee_unreached)"))),
            vec!["lessons/b.md"]
        );
    }

    #[test]
    fn ignore_case_word_and_regex_follow_rg() {
        let mut input = search("team.get");
        input.ignore_case = true;
        assert_eq!(paths(&run(&input)), vec!["decisions/a.md", "notes/c.md"]);
        let mut input = search("team");
        input.word = true;
        input.ignore_case = true;
        // `teamget` is no word match; `team.get` and `TEAM.GET` are.
        assert_eq!(paths(&run(&input)), vec!["decisions/a.md", "notes/c.md"]);
        let mut input = search(r"5\d\d \(");
        input.regex = true;
        assert_eq!(paths(&run(&input)), vec!["lessons/b.md"]);
        let mut input = search("(unclosed");
        input.regex = true;
        assert!(page(&input, Vec::new()).is_err());
    }

    #[test]
    fn a_page_cites_at_most_the_documents_one_result_may_cite() {
        let docs: Vec<(String, String)> = (0..450)
            .map(|i| (format!("notes/{i:03}.md"), "applies_to: [x]".to_owned()))
            .collect();
        let (mut seen, mut after, mut pages) = (0, None, 0);
        loop {
            let mut input = search("applies_to");
            input.after = after.clone();
            let result = page(
                &input,
                docs.iter()
                    .map(|(p, c)| (p.as_str(), c.as_str(), json!({}))),
            )
            .unwrap();
            let count = result["documents"].as_u64().unwrap() as usize;
            assert!(count <= PAGE_DOCUMENTS);
            seen += count;
            pages += 1;
            if result["complete"] == true {
                break;
            }
            after = result["next"].as_str().map(str::to_owned);
        }
        assert_eq!((seen, pages), (450, 3));
    }

    #[test]
    fn pages_stay_under_the_budget_and_continue_after_the_last_path() {
        let big = format!("{}{}", "match\n".repeat(10), "x".repeat(PAGE_BYTES / 3));
        let docs: Vec<(String, String)> = (0..8)
            .map(|i| (format!("notes/{i:02}.md"), format!("{big}match")))
            .collect();
        // Long lines are cut, so pages fill by entries; make entries large through extra data.
        let mut seen = Vec::new();
        let mut after = None;
        loop {
            let mut input = search("match");
            input.after = after.clone();
            let result = page(
                &input,
                docs.iter().map(|(p, c)| {
                    (
                        p.as_str(),
                        c.as_str(),
                        json!({"pad": "p".repeat(PAGE_BYTES / 3)}),
                    )
                }),
            )
            .unwrap();
            assert!(result.to_string().len() < 2 * PAGE_BYTES);
            seen.extend(paths(&result).iter().map(|p| p.to_string()));
            if result["complete"] == true {
                break;
            }
            after = result["next"].as_str().map(str::to_owned);
        }
        assert_eq!(seen.len(), 8);
        assert_eq!(seen[0], "notes/00.md");
    }
}
