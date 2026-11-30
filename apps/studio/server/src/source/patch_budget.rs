//! How much of a patch a review shows. A review reads at most [`PATCH_BUDGET`] bytes of a
//! patch: a larger one keeps its whole files that fit, in order, and every other file gets a
//! short section that says its diff is too large to show here. Approving and merging a change
//! never read its patch, so neither depends on how large it is.

/// The most bytes of one patch a review reads and shows.
pub(crate) const PATCH_BUDGET: usize = 1024 * 1024;

/// The most bytes of one per-file count listing (`git diff --numstat -z`) a review reads.
/// The review lists the first files of a change only, so the rest is not needed.
pub(crate) const STATS_BUDGET: usize = 1024 * 1024;

/// What a file's section says when its diff is not shown. It is a plain line, so the review
/// shows it as text under the file's name.
pub(crate) const TOO_LARGE: &str =
    "Diff too large to show here. Read this file in your Git client.";

/// `read` (the first bytes of a patch) as a review shows it. When the patch was `cut` short,
/// its last file section is incomplete and is dropped; every file of `paths` that has no
/// section then gets one that says its diff is too large to show here.
pub(crate) fn shown(read: &str, cut: bool, paths: &[&str]) -> String {
    if !cut {
        return read.to_owned();
    }
    let kept = match read.rfind("\ndiff --git ") {
        Some(end) => &read[..=end],
        None => "",
    };
    // The header lines of the sections kept: a renamed or copied file's names both paths.
    let headers: std::collections::HashSet<&str> = kept
        .lines()
        .filter(|line| {
            [
                "diff --git ",
                "+++ b/",
                "--- a/",
                "rename from ",
                "rename to ",
            ]
            .iter()
            .any(|start| line.starts_with(start))
        })
        .collect();
    let mut shown = kept.to_owned();
    for path in paths {
        let header = format!("diff --git a/{path} b/{path}");
        let present = [
            header.clone(),
            format!("+++ b/{path}"),
            format!("--- a/{path}"),
            format!("rename from {path}"),
            format!("rename to {path}"),
        ]
        .iter()
        .any(|line| headers.contains(line.as_str()));
        if !present {
            shown.push_str(&header);
            shown.push('\n');
            shown.push_str(TOO_LARGE);
            shown.push('\n');
        }
    }
    if paths.is_empty() {
        shown.push_str(TOO_LARGE);
        shown.push('\n');
    }
    shown
}

/// The complete entries of a NUL-separated listing that was `cut` short: the last, partial
/// entry is dropped.
pub(crate) fn whole_entries(read: &str, cut: bool) -> &str {
    if !cut {
        return read;
    }
    match read.rfind('\0') {
        Some(end) => &read[..=end],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(path: &str, body: &str) -> String {
        format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{body}")
    }

    #[test]
    fn a_whole_patch_is_shown_as_it_is() {
        let patch = section("a.txt", "+one\n");
        assert_eq!(shown(&patch, false, &["a.txt"]), patch);
    }

    #[test]
    fn a_cut_patch_keeps_whole_files_and_marks_the_rest() {
        let first = section("a.txt", "+one\n");
        let read = format!("{first}{}", section("b.txt", "+partial"));
        let shown = shown(&read, true, &["a.txt", "b.txt", "c.txt"]);
        assert!(shown.starts_with(&first), "{shown}");
        assert!(!shown.contains("+partial"), "{shown}");
        for path in ["b.txt", "c.txt"] {
            assert!(
                shown.contains(&format!("diff --git a/{path} b/{path}\n{TOO_LARGE}\n")),
                "{shown}"
            );
        }
        assert_eq!(shown.matches("diff --git a/a.txt").count(), 1);
    }

    #[test]
    fn a_single_file_too_large_is_only_marked() {
        let read = section("big.txt", "-line\n-line");
        let shown = shown(&read, true, &["big.txt"]);
        assert_eq!(
            shown,
            format!("diff --git a/big.txt b/big.txt\n{TOO_LARGE}\n")
        );
    }

    #[test]
    fn a_renamed_file_already_shown_is_not_marked() {
        let renamed = "diff --git a/old.txt b/new.txt\nsimilarity index 90%\nrename from old.txt\nrename to new.txt\n";
        let read = format!("{renamed}{}", section("c.txt", "+partial"));
        let shown = shown(&read, true, &["new.txt", "old.txt", "c.txt"]);
        assert_eq!(shown.matches(TOO_LARGE).count(), 1, "{shown}");
    }

    #[test]
    fn a_cut_patch_with_no_listed_files_still_says_so() {
        assert_eq!(shown("diff --git a/x", true, &[]), format!("{TOO_LARGE}\n"));
    }

    #[test]
    fn a_cut_listing_drops_its_partial_entry() {
        assert_eq!(whole_entries("1\t2\ta\u{0}3\t4\tb", true), "1\t2\ta\u{0}");
        assert_eq!(whole_entries("1\t2\ta\u{0}3", false), "1\t2\ta\u{0}3");
        assert_eq!(whole_entries("1\t2", true), "");
    }
}
