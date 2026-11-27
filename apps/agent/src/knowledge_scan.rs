//! Lists Chief's draft tree on disk in checked pages, with no limit on the number of files.
//!
//! The rescan replaces the working copy with what it lists, and a checkpoint publishes the
//! copy as changes against its base. A file the listing leaves out is published as removed.
//! Until 27 November 2026 the listing stopped at 500 files (`find | head -n 500`), so a
//! project with more documents would have lost every document after the 500th at its next
//! checkpoint. The listing is now read in pages of [`PAGE`] paths. Each page ends with a
//! marker, and the pages must add up to the count the tree reported, so a listing that a
//! sandbox cut short is an error, never a silent drop.
use adam::RuntimeSandboxSession;
use anyhow::ensure;

/// Paths in one page of the listing; well inside any sandbox output limit.
const PAGE: usize = 500;
/// The draft tree, relative to the workspace root.
const TREE: &str = "knowledge/drafts";
/// Ends each page, so a page cut short is seen.
const END: &str = "__end_of_page__";
/// The tree does not exist yet.
const NONE: &str = "__no_drafts__";

/// Every draft path on disk, relative to the draft tree, or `None` when there is no tree.
pub(crate) async fn draft_paths(
    sandbox: &dyn RuntimeSandboxSession,
) -> anyhow::Result<Option<Vec<String>>> {
    let Some(count) = tree_count(sandbox).await? else {
        return Ok(None);
    };
    let mut paths = Vec::with_capacity(count);
    while paths.len() < count {
        let stdout = run(sandbox, &page_command(paths.len() + 1)).await?;
        let page = page_paths(&stdout, PAGE.min(count - paths.len()))?;
        paths.extend(page);
    }
    // A file added or removed while the pages were read shifts them: list again.
    ensure!(
        tree_count(sandbox).await? == Some(count),
        "The draft tree changed while it was listed; try again"
    );
    Ok(Some(paths))
}

async fn tree_count(sandbox: &dyn RuntimeSandboxSession) -> anyhow::Result<Option<usize>> {
    let stdout = run(sandbox, &count_command()).await?;
    if stdout.contains(NONE) {
        return Ok(None);
    }
    parse_count(&stdout).map(Some)
}

async fn run(sandbox: &dyn RuntimeSandboxSession, command: &str) -> anyhow::Result<String> {
    let listing = sandbox
        .run(adam::sandbox::SandboxRunOptions::shell(command))
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    ensure!(
        listing.exit_code == 0,
        "Could not list the draft tree on disk: {}",
        listing.stderr.trim()
    );
    Ok(listing.stdout)
}

/// Commands run at the workspace root, whether or not /workspace is literal.
fn count_command() -> String {
    format!(
        "cd /workspace 2>/dev/null; test -d {TREE} || {{ echo {NONE}; exit 0; }}; \
         find {TREE} -type f -name '*.md' | wc -l"
    )
}

/// Paths `start` to `start + PAGE - 1` of the sorted listing (1-based), then the marker.
fn page_command(start: usize) -> String {
    let end = start + PAGE - 1;
    format!(
        "cd /workspace 2>/dev/null; find {TREE} -type f -name '*.md' | LC_ALL=C sort | \
         sed -n '{start},{end}p'; echo {END}"
    )
}

fn parse_count(stdout: &str) -> anyhow::Result<usize> {
    stdout
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Could not count the draft tree on disk: {}", stdout.trim()))
}

/// The paths of one page, which must hold exactly `expected` paths and end with the marker.
fn page_paths(stdout: &str, expected: usize) -> anyhow::Result<Vec<String>> {
    let mut lines: Vec<&str> = stdout.lines().map(str::trim).collect();
    ensure!(
        lines.last() == Some(&END),
        "The draft tree listing was cut short; nothing was changed"
    );
    lines.pop();
    let paths: Vec<String> = lines
        .into_iter()
        .filter_map(|line| line.strip_prefix(&format!("{TREE}/")))
        .map(str::to_owned)
        .collect();
    ensure!(
        paths.len() == expected,
        "The draft tree listing has {} paths where {expected} were expected; try again",
        paths.len()
    );
    Ok(paths)
}

/// Draft paths a checkpoint would publish as removed although a file is still on disk
/// there that the working copy does not hold: the rescan did not see it. `removed` are the
/// base paths of the files the checkpoint removes, `kept` the working copy's paths and
/// `on_disk` whether a draft file exists at a path.
pub(crate) async fn unseen_removals<F, Fut>(
    removed: &[String],
    kept: &[String],
    on_disk: F,
) -> anyhow::Result<Vec<String>>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<bool>>,
{
    let mut unseen = Vec::new();
    for path in removed {
        if !kept.contains(path) && on_disk(path.clone()).await? {
            unseen.push(path.clone());
        }
    }
    Ok(unseen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(range: std::ops::Range<usize>) -> String {
        let mut out: String = range
            .map(|i| format!("{TREE}/notes/doc-{i:05}.md\n"))
            .collect();
        out.push_str(END);
        out.push('\n');
        out
    }

    #[test]
    fn the_listing_has_no_file_limit_and_reads_in_pages() {
        assert!(!count_command().contains("head"));
        assert!(page_command(1).contains("sed -n '1,500p'"));
        assert!(page_command(1001).contains("sed -n '1001,1500p'"));
        assert_eq!(parse_count("  1400\n").unwrap(), 1400);
        // 1,400 documents: two full pages and one of 400.
        let mut all = Vec::new();
        for (start, expected) in [(0, 500), (500, 500), (1000, 400)] {
            all.extend(page_paths(&page(start..start + expected), expected).unwrap());
        }
        assert_eq!(all.len(), 1400);
        assert_eq!(all[1399], "notes/doc-01399.md");
    }

    #[test]
    fn a_listing_cut_short_is_refused_not_kept() {
        let cut: String = page(0..500)
            .lines()
            .take(320)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(page_paths(&cut, 500).is_err(), "no end marker");
        assert!(page_paths(&page(0..320), 500).is_err(), "too few paths");
    }

    #[tokio::test]
    async fn a_checkpoint_never_removes_a_file_still_on_disk_that_the_scan_missed() {
        let removed = vec![
            "notes/gone.md".to_owned(),
            "notes/missed.md".to_owned(),
            "notes/moved-here.md".to_owned(),
        ];
        // Another file now holds moved-here.md, and the copy has it: that is accounted for.
        let kept = vec!["notes/moved-here.md".to_owned()];
        let unseen = unseen_removals(&removed, &kept, |path| async move {
            Ok(path != "notes/gone.md")
        })
        .await
        .unwrap();
        assert_eq!(unseen, vec!["notes/missed.md".to_owned()]);
    }
}
