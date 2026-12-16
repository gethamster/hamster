//! v1 ambient engagement reads English messages only (features/slack-and-teams-team-bots.md,
//! D12). No model call: a script count on the message's own words.

/// Fewer letters than this, after links and code are taken out, is too little to judge: kept.
const MIN_LETTERS: usize = 12;
/// More than this share of non-Latin letters drops the message (30 percent).
const MAX_NON_LATIN_PERCENT: usize = 30;

/// Whether an unaddressed message may be English. Links, Slack tokens (`<…>`: links, mentions,
/// channels) and code spans are removed first. A short remainder is kept; otherwise the message
/// is dropped when more than 30 percent of its letters are outside the Latin script.
// ponytail: Latin script stands in for English, so French or German pass; add a language
// detector only if non-English Latin chatter turns out to cost decisions.
pub(crate) fn looks_english(text: &str) -> bool {
    let words = without_code(text);
    let words = without_tokens(&words);
    let (mut letters, mut non_latin) = (0usize, 0usize);
    for word in words.split_whitespace().filter(|w| !is_url(w)) {
        for c in word.chars().filter(|c| c.is_alphabetic()) {
            letters += 1;
            if !is_latin(c) {
                non_latin += 1;
            }
        }
    }
    letters < MIN_LETTERS || non_latin * 100 <= letters * MAX_NON_LATIN_PERCENT
}

/// Drops fenced (```) and inline (`) code spans; an unclosed fence or tick keeps its text.
fn without_code(text: &str) -> String {
    let drop_odd = |text: &str, fence: &str| -> String {
        let parts: Vec<&str> = text.split(fence).collect();
        if parts.len().is_multiple_of(2) {
            return text.to_owned();
        }
        parts
            .iter()
            .step_by(2)
            .copied()
            .collect::<Vec<_>>()
            .join(" ")
    };
    drop_odd(&drop_odd(text, "```"), "`")
}

/// Drops Slack's `<…>` tokens: `<https://…|label>`, `<@U…>`, `<#C…|name>`.
fn without_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = false;
    for c in text.chars() {
        match c {
            '<' => depth = true,
            '>' if depth => {
                depth = false;
                out.push(' ');
            }
            _ if !depth => out.push(c),
            _ => {}
        }
    }
    out
}

fn is_url(word: &str) -> bool {
    let w = word.to_ascii_lowercase();
    w.starts_with("http://") || w.starts_with("https://") || w.starts_with("www.")
}

/// Basic Latin, Latin-1 letters, Latin Extended-A/B and Latin Extended Additional.
fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic()
        || (('\u{00C0}'..='\u{024F}').contains(&c) && c != '\u{00D7}' && c != '\u{00F7}')
        || ('\u{1E00}'..='\u{1EFF}').contains(&c)
}

#[cfg(test)]
mod tests {
    use super::looks_english as english;

    #[test]
    fn looks_english() {
        // English, with or without links, mentions and code, is kept.
        assert!(english(
            "Should we move the release checks before the deploy step?"
        ));
        assert!(english(
            "see https://example.com/docs/release-notes for the rollout plan"
        ));
        assert!(english(
            "<@U123> the build in <#C9|deploys> fails on `cargo test --lib` again"
        ));
        // Accented Latin letters count as Latin.
        assert!(english("Le déploiement échoue encore après la mise à jour"));
        // Too few letters to judge is kept, whatever the script.
        assert!(english("ok 👍"));
        assert!(english("今日はいい天気"));
        assert!(english("ок спасибо"));
        // Mostly another script is dropped.
        assert!(!english(
            "今日はリリースの前にテストをもう一度実行してください"
        ));
        assert!(!english("Нам нужно перенести проверку релиза до деплоя"));
        assert!(!english("ok so 我们需要在发布之前再运行一次测试和检查"));
        // Non-Latin text only inside code or a link does not count.
        assert!(english(
            "the error text is `Нам нужно перенести проверку релиза` from the script"
        ));
        assert!(english(
            "read <https://ru.example.com/док|документация> about release checks"
        ));
        // Boundaries: 12 letters is judged; 30 percent non-Latin is kept, above it is dropped.
        assert!(!english("abcdefgh жзий"));
        assert!(english("abcdefg жзий"));
        assert!(english("abcdefghijklmn жзийкл"));
        assert!(!english("abcdefghijklm жзийкл"));
    }
}
