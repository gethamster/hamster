//! Tool inputs for project vocabulary: Chief's in-turn correction and a vocabulary
//! run's single proposal. Studio verifies both; nothing here grants authority.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvoidName {
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

/// A term's names and meaning.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TermDraft {
    /// The name to use.
    pub preferred: String,
    /// Other names it answers to, as people or the code use them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Names never to use, each with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<AvoidName>,
    /// Business identity and population, in one or two sentences.
    pub definition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// Code anchors such as table:briefs, copied whole from the snapshot's `candidateAnchors`.
    /// Leave it out when none fits: any other anchor is left out of the term.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub represents: Vec<String>,
}

/// A person's correction of the project's vocabulary, recorded in the same turn.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Correction {
    /// A stable ID for this one correction; retry with the same ID.
    pub operation_id: String,
    /// The ID (a UUID) of the term being corrected, never its name; omit to name a new concept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub term_id: Option<String>,
    pub preferred: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<AvoidName>,
    /// The person's own words for what it means; may be empty when only names change. A new
    /// concept needs it.
    #[serde(default)]
    pub definition: String,
    /// How to write about the concept, in the person's own words (at most 300 characters):
    /// set only when they state it. An empty string clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    /// The term's relations, replacing the ones it has (omit to keep them): each names a term
    /// the person's message names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<Relation>>,
}

/// What a relation says about two terms. Never a rule.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    /// This term is a kind of the other term in this project.
    KindOf,
    /// This term is part of the other term in this project.
    PartOf,
    /// This term is the same concept as a term in another project of the organization.
    SameAsIn,
}

/// One relation from a term to another term.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Relation {
    pub rel: RelationKind,
    /// The other term's ID.
    pub term: String,
    /// The other term's project, for same_as_in only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunRef {
    pub run_id: String,
    /// Only when the snapshot has `moreTerms`: up to 20 names or IDs of those terms, to read them
    /// in full. Leave it out on the first call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terms: Vec<String>,
}

/// Changes to an existing term.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Patch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_avoid: Vec<AvoidName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<String>>,
    /// Copied whole from the snapshot's `candidateAnchors`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_represents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Operation {
    #[serde(rename_all = "camelCase")]
    CreateTerm {
        term: TermDraft,
        /// `evidenceId` values from the snapshot, copied whole.
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    ReviseTerm {
        /// The term's `id` from the snapshot's `terms` (a UUID), never its path or name.
        target: String,
        expected_sha: String,
        patch: Patch,
        /// `evidenceId` values from the snapshot, copied whole.
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    MergeTerms {
        /// The term's `id` from the snapshot's `terms` (a UUID), never its path or name.
        keep: String,
        /// The term's `id` from the snapshot's `terms` (a UUID), never its path or name.
        retire: String,
        /// `evidenceId` values from the snapshot, copied whole.
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    DropAnchor {
        /// The `id` of a term listed in the snapshot's `review`; any other term is refused.
        target: String,
        expected_sha: String,
        anchor: String,
    },
    #[serde(rename_all = "camelCase")]
    RetireTerm {
        /// The `id` of a term listed in the snapshot's `review`; any other term is refused.
        target: String,
        expected_sha: String,
        reason: String,
    },
    #[serde(rename_all = "camelCase")]
    ResolveClash {
        /// The term's `id` from the snapshot's `terms` (a UUID), never its path or name.
        keep: String,
        /// The term's `id` from the snapshot's `terms` (a UUID), never its path or name.
        other: String,
        phrase: String,
        /// `evidenceId` values from the snapshot, copied whole.
        evidence: Vec<String>,
    },
    /// One sentence of the cited evidence says this term is a kind of, or part of, another
    /// term, or the same concept as a term listed in otherProjects (same_as_in, with project).
    #[serde(rename_all = "camelCase")]
    RelateTerms {
        /// The term's `id` from the snapshot's `terms` (a UUID), never its path or name.
        term: String,
        expected_sha: String,
        rel: RelationKind,
        /// The other term's `id` (a UUID): from `terms`, or from `otherProjects` for same_as_in.
        target: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// `evidenceId` values from the snapshot, copied whole.
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Reviewed {
        /// The `id` of a term listed in the snapshot's `review`; any other term is refused.
        term: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoChange {
    pub reason: String,
}

/// The single proposal of a vocabulary run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proposal {
    /// The run's ID from this conversation's System message.
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Operation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_change: Option<NoChange>,
}

/// Check this delivery's added code and text against the project's vocabulary.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminologyCheck {
    /// Stable ID; a retry with the same ID returns the recorded check.
    pub operation_id: String,
}

/// Most bytes of added lines sent for one check.
const MAX_ADDED: usize = 192 * 1024;

/// Lines this delivery added in every repository of the workspace, compared with each
/// repository's first commit on this branch's history that has an upstream, or its root.
pub fn added_lines(workspace: &std::path::Path) -> String {
    let repositories: Vec<std::path::PathBuf> = if workspace.join(".git").exists() {
        vec![workspace.into()]
    } else {
        std::fs::read_dir(workspace)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(".git").exists())
            .collect()
    };
    let git = |dir: &std::path::Path, args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let mut out = String::new();
    for repo in repositories {
        let base = git(&repo, &["merge-base", "HEAD", "@{upstream}"])
            .or_else(|| {
                git(&repo, &["rev-list", "--max-parents=0", "HEAD"])
                    .map(|r| r.lines().last().unwrap_or("").to_owned())
            })
            .unwrap_or_default();
        let base = base.trim();
        if base.is_empty() {
            continue;
        }
        let diff = git(&repo, &["diff", "--unified=0", "--no-color", base]).unwrap_or_default();
        for line in diff.lines() {
            if let Some(added) = line.strip_prefix('+').filter(|l| !l.starts_with("++")) {
                if out.len() + added.len() + 1 > MAX_ADDED {
                    return out;
                }
                out.push_str(added);
                out.push('\n');
            }
        }
    }
    out
}

/// Tool entry: send the added lines to System, which checks and records them.
pub async fn check(
    client: crate::client::StudioClient,
    input: TerminologyCheck,
) -> anyhow::Result<serde_json::Value> {
    use anyhow::Context;
    let binding = crate::minion::binding()?
        .filter(|b| b.kind == "thread")
        .context("The terminology check runs only inside a thread environment")?;
    let (_, workspace) = crate::coding::sandbox_dirs();
    let added = added_lines(&workspace);
    let revisions = crate::validation::revisions(&workspace);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    client
        .execute(
            "terminology.check",
            serde_json::json!({"operationId":input.operation_id,"generation":binding.generation,"added":added,"revisions":revisions,"startedAt":now,"finishedAt":now}),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A first read sends what every Studio takes; only a later read names terms.
    #[test]
    fn a_snapshot_read_names_terms_only_when_it_asks_for_some() {
        let first: RunRef = serde_json::from_value(json!({"runId":"r"})).unwrap();
        assert_eq!(serde_json::to_value(first).unwrap(), json!({"runId":"r"}));
        let more = json!({"runId":"r","terms":["Billing window"]});
        let read: RunRef = serde_json::from_value(more.clone()).unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), more);
    }
}
