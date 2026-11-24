//! What merging an approved head into its base branch as it is now gives.
//!
//! A change is frozen at an exact head. When its base branch moves on, the head can still
//! land with a merge commit of the current base and that head, as long as the two don't
//! conflict. Studio reads that without a working tree and never writes to the change's
//! branch.
use super::git::Checkout;
use crate::error::{AppError, AppResult};

/// The most conflicting paths a landing names.
const PATHS_MAX: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Landing {
    /// The tree the merge commit of the base and the head has. When the head contains the
    /// base, it is the head's own tree.
    Tree(String),
    /// The base already contains the head: there is nothing to merge.
    Merged,
    /// The paths where the head and the base conflict.
    Conflict(Vec<String>),
}

/// Read what merging `head` into `base` gives. Both commits must be in `checkout`.
pub(super) async fn landing(checkout: &Checkout, base: &str, head: &str) -> AppResult<Landing> {
    if ancestor(checkout, base, head).await? {
        let tree = checkout
            .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
            .await?;
        return Ok(Landing::Tree(tree));
    }
    if ancestor(checkout, head, base).await? {
        return Ok(Landing::Merged);
    }
    let (code, output) = checkout
        .exit(
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                base,
                head,
            ],
            None,
            None,
        )
        .await?;
    let mut lines = output.lines();
    let tree = lines.next().unwrap_or_default().trim().to_owned();
    match code {
        0 if is_oid(&tree) => Ok(Landing::Tree(tree)),
        1 => {
            let mut paths: Vec<String> = Vec::new();
            for path in lines.filter(|path| !path.is_empty()) {
                if !paths.iter().any(|seen| seen == path) {
                    paths.push(path.to_owned());
                }
            }
            paths.truncate(PATHS_MAX);
            Ok(Landing::Conflict(paths))
        }
        _ => Err(unreadable()),
    }
}

async fn ancestor(checkout: &Checkout, ancestor: &str, of: &str) -> AppResult<bool> {
    match checkout
        .exit(&["merge-base", "--is-ancestor", ancestor, of], None, None)
        .await?
    {
        (0, _) => Ok(true),
        (1, _) => Ok(false),
        _ => Err(unreadable()),
    }
}

fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn unreadable() -> AppError {
    AppError::Unavailable("Our Git revision could not be read. Refresh to try again.".into())
}

/// The conflicting paths as a blocker names them: the first five, then how many more.
pub(crate) fn listed(paths: &[String]) -> String {
    let listed = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    match paths.len().saturating_sub(5) {
        0 => listed,
        more => format!("{listed} and {more} more"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_names_five_paths_then_a_count() {
        let paths: Vec<String> = (1..=7).map(|n| format!("f{n}")).collect();
        assert_eq!(listed(&paths[..2]), "f1, f2");
        assert_eq!(listed(&paths), "f1, f2, f3, f4, f5 and 2 more");
    }
}
