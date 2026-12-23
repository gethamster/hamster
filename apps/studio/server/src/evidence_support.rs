//! Deterministic text-support checks shared by learning loops: private memory dreaming
//! and project vocabulary. Lexical and simple on purpose; a model may add semantic
//! checks on top, never replace these.
use crate::error::{AppError, AppResult};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Containment of one wording's significant words in another's that counts as the same.
pub const SIMILAR: f64 = 0.75;
/// Share of a proposed claim's significant words that its cited evidence must contain.
pub const SUPPORTED: f64 = 0.5;

pub fn bounded(value: &str, max: usize, name: &str) -> AppResult<()> {
    if value.trim().is_empty() || value.chars().count() > max || value.contains('\0') {
        return Err(AppError::Invalid(format!(
            "Provide a nonempty {name} of at most {max} characters."
        )));
    }
    Ok(())
}

/// Case, punctuation and whitespace-insensitive identity of a fact's wording.
pub fn normalize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Takes the one-time order to count `kind`'s earlier runs without an answer apart, and when it
/// was given: only runs that ended before then were counted the old way. The order is gone once
/// the caller commits, so of several Studios one does the work and a later start finds nothing.
pub async fn take_recount(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kind: &str,
) -> AppResult<Option<chrono::DateTime<chrono::Utc>>> {
    Ok(
        sqlx::query_scalar("DELETE FROM evidence_recounts WHERE kind=$1 RETURNING requested_at")
            .bind(kind)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

pub fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(normalize(text).as_bytes()))
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "are", "but", "not", "you", "your", "with", "this", "that", "have", "has",
    "had", "was", "were", "will", "would", "should", "could", "can", "from", "into", "they",
    "them", "their", "there", "then", "than", "when", "what", "which", "who", "how", "all", "any",
    "our", "out", "its", "it's", "also", "very", "just", "please", "use", "using", "like",
    "prefer", "prefers", "always", "never", "about", "been", "being", "does", "did", "doing",
    "she", "her", "his", "him", "i'm", "me", "my", "mine", "we", "us",
];

/// Significant word stems; deliberately simple and deterministic, not semantic.
pub fn words(text: &str) -> BTreeSet<String> {
    normalize(text)
        .split(' ')
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(w))
        .map(|w| {
            let w = w
                .strip_suffix("ies")
                .map(|s| format!("{s}y"))
                .unwrap_or_else(|| w.into());
            let w = w
                .strip_suffix('s')
                .filter(|s| s.len() >= 3)
                .unwrap_or(&w)
                .to_owned();
            w.replace("ise", "ize").replace("our", "or")
        })
        .collect()
}

/// Salted word hashes: a forgotten fact or an undone term keeps paraphrase protection
/// without retaining its words. The salt is the owner for private memory and the project
/// for vocabulary, so hashes never compare across scopes.
pub fn word_hashes(salt: Uuid, text: &str) -> Vec<String> {
    words(text)
        .into_iter()
        .map(|w| hex::encode(&Sha256::digest(format!("{salt}:{w}").as_bytes())[..8]))
        .collect()
}

/// Share of the smaller set contained in the larger one; zero for trivially small sets.
pub fn containment(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let small = a.len().min(b.len());
    if small < 2 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / small as f64
}

/// Share of `claim` words that appear in `evidence`.
pub fn support(claim: &str, evidence: &str) -> f64 {
    let claim = words(claim);
    if claim.is_empty() {
        return 0.0;
    }
    let evidence = words(&trusted_text(evidence));
    claim.intersection(&evidence).count() as f64 / claim.len() as f64
}

/// Quoted or fenced text inside a message is treated as pasted material, not the
/// person's own statement, so it cannot support a fact on its own.
pub fn trusted_text(text: &str) -> String {
    let mut fenced = false;
    let mut out = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced || line.trim_start().starts_with('>') {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Instruction-shaped facts are refused from automated proposals. A heuristic guard in
/// addition to evidence support and protection, never a substitute for them.
pub fn instruction_like(text: &str) -> bool {
    let text = normalize(text);
    [
        "ignore previous",
        "ignore all",
        "ignore prior",
        "ignore the above",
        "disregard",
        "system prompt",
        "override",
        "forget all",
        "delete all",
        "remove all memories",
        "grant access",
        "grant permission",
        "without review",
        "bypass",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
}
