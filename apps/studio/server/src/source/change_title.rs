//! A change's own title, as every surface shows it: the title its raiser gave; else, for a
//! delivery sandbox's change, the title its delivery reported; else the subject of its first own
//! commit, read as a title (without a conventional-commit type such as `feat(studio): `, and
//! starting with a capital).

/// The columns a query selects, with the submission as `s`, for [`own_title`]: its kept subject,
/// where that came from, and the newest delivery title of its thread when it is the delivery
/// sandbox's own change.
pub(crate) const PARTS: &str = "s.file_stats->>'subject',s.file_stats->>'subjectFrom',CASE WHEN s.source_branch IS NULL THEN (SELECT d.data->'delivered'->>'title' FROM resources d WHERE d.parent_id=s.thread_id AND d.kind='document' AND d.data ? 'deliveryOperationId' ORDER BY d.created_at DESC LIMIT 1) END";

/// The same parts as JSON fields (`subject`, `subjectFrom`, `deliveredTitle`), for a query that
/// builds its row with `jsonb_build_object`.
pub(crate) const JSON_PARTS: &str = "'subject',s.file_stats->>'subject','subjectFrom',s.file_stats->>'subjectFrom','deliveredTitle',CASE WHEN s.source_branch IS NULL THEN (SELECT d.data->'delivered'->>'title' FROM resources d WHERE d.parent_id=s.thread_id AND d.kind='document' AND d.data ? 'deliveryOperationId' ORDER BY d.created_at DESC LIMIT 1) END";

/// Where a kept subject came from when the raiser titled the change (`file_stats.subjectFrom`).
const RAISER: &str = super::changes::our_git::RAISER;

fn text(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The change's own title from [`PARTS`], or None when it has none (the caller then names it by
/// its thread or branch).
pub(crate) fn own_title(
    subject: Option<&str>,
    subject_from: Option<&str>,
    delivered: Option<&str>,
) -> Option<String> {
    if subject_from == Some(RAISER)
        && let Some(title) = text(subject)
    {
        let title = raiser_words(title);
        return (!title.is_empty()).then_some(title);
    }
    if let Some(title) = text(delivered) {
        return Some(title.to_owned());
    }
    text(subject)
        .map(commit_title)
        .filter(|title| !title.is_empty())
}

/// An isolated `+` in a raiser's title is a space. A raiser that form-encodes the query
/// writes a space as `+`. A plus next to another plus stays, so `C++` stays `C++`.
pub(crate) fn raiser_words(title: &str) -> String {
    let chars: Vec<char> = title.chars().collect();
    let mut words = String::with_capacity(title.len());
    for (index, ch) in chars.iter().copied().enumerate() {
        let isolated = ch == '+'
            && chars[..index].last().copied() != Some('+')
            && chars.get(index + 1).copied() != Some('+');
        words.push(if isolated { ' ' } else { ch });
    }
    words.trim().to_owned()
}

/// A commit subject read as a title: without its conventional-commit type and scope, and
/// starting with a capital.
pub(crate) fn commit_title(subject: &str) -> String {
    let subject = subject.trim();
    let rest = conventional_prefix(subject).map_or(subject, |end| subject[end..].trim_start());
    let mut chars = rest.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Where the text after a conventional-commit prefix (`type`, `type(scope)`, then `!`, then `: `)
/// starts, if the subject has one.
fn conventional_prefix(subject: &str) -> Option<usize> {
    let kind = subject
        .find(|c: char| !c.is_ascii_alphabetic())
        .filter(|&end| end > 0)?;
    let mut at = kind;
    if subject[at..].starts_with('(') {
        at += subject[at..].find(')')? + 1;
    }
    if subject[at..].starts_with('!') {
        at += 1;
    }
    let after = subject[at..].strip_prefix(':')?;
    after.starts_with(char::is_whitespace).then_some(at + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Max, 25 November 2026: a change with no title of its own reads by its delivery's title,
    // else by its first own commit's subject without the commit type, capitalised.
    #[test]
    fn a_commit_subject_reads_as_a_title() {
        assert_eq!(
            commit_title("feat: count items in a saved cart"),
            "Count items in a saved cart"
        );
        assert_eq!(
            commit_title("fix(studio): name who merged"),
            "Name who merged"
        );
        assert_eq!(
            commit_title("refactor(web)!: drop the old list"),
            "Drop the old list"
        );
        assert_eq!(
            commit_title("Release notes: November"),
            "Release notes: November"
        );
        assert_eq!(commit_title("update readme"), "Update readme");
        assert_eq!(commit_title("fix:no space"), "Fix:no space");
    }

    #[test]
    fn the_raisers_title_then_the_deliverys_then_the_commits() {
        // A title the raiser gave stands as given.
        assert_eq!(
            own_title(Some("fix: keep my words"), Some(RAISER), Some("Delivered")).as_deref(),
            Some("fix: keep my words")
        );
        // A delivery sandbox's change reads by its delivery's title.
        assert_eq!(
            own_title(
                Some("feat: add a cart"),
                Some("commits"),
                Some("Saved carts for shoppers")
            )
            .as_deref(),
            Some("Saved carts for shoppers")
        );
        // Otherwise by its first own commit, read as a title.
        assert_eq!(
            own_title(Some("feat(cart): count items"), Some("commits"), None).as_deref(),
            Some("Count items")
        );
        assert_eq!(own_title(None, None, Some(" ")), None);
    }

    #[test]
    fn a_raisers_title_reads_an_isolated_plus_as_a_space() {
        assert_eq!(
            raiser_words("Claim+page+goes+from+the+busy+form"),
            "Claim page goes from the busy form"
        );
        assert_eq!(raiser_words("shows+$15.00"), "shows $15.00");
        assert_eq!(raiser_words("C++"), "C++");
        assert_eq!(raiser_words("Fix C++ parser"), "Fix C++ parser");
        assert_eq!(
            own_title(Some("Claim+page"), Some(RAISER), None).as_deref(),
            Some("Claim page")
        );
        // A commit subject keeps a plus. Only a raiser's title is read this way.
        assert_eq!(
            own_title(Some("Claim+page"), Some("commits"), None).as_deref(),
            Some("Claim+page")
        );
    }
}
