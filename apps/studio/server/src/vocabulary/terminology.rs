//! The delivery terminology check (ADR 0012): the lines a delivery added, read as words
//! and as split identifiers (`TenantGroup`, `tenant_group`), checked against the
//! vocabulary its scope was bound with. It reports avoided names and their preferred
//! term; it never blocks completion (decision D5).
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Most findings one check reports.
const MAX_FINDINGS: usize = 50;

/// Words and identifier phrases of the added text, one normalized line per source line.
fn readable(added: &str) -> String {
    let mut out = String::with_capacity(added.len() * 2);
    for line in added.lines() {
        out.push_str(line);
        out.push('\n');
        // Identifiers split into words, so `TenantGroupId` is read as "tenant group id".
        for word in line.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            if let Some(phrase) = system_product_inventory::identifier_phrase(word)
                && phrase.contains(' ')
            {
                out.push_str(&phrase);
                out.push('\n');
            }
        }
    }
    out
}

/// Avoided names the added text uses, with the preferred term to use instead.
pub fn findings(vocabulary: &Value, added: &str) -> Vec<Value> {
    let text = readable(added);
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for term in vocabulary.as_array().into_iter().flatten() {
        let spec = &term["term"];
        let Some(preferred) = spec["preferred"].as_str() else {
            continue;
        };
        for avoided in spec["avoid"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["name"].as_str())
        {
            let hits = text
                .lines()
                .filter(|line| super::verify::phrase_in(line, avoided))
                .count();
            if hits > 0 {
                *counts
                    .entry((avoided.to_owned(), preferred.to_owned()))
                    .or_default() += hits;
            }
        }
    }
    counts
        .into_iter()
        .take(MAX_FINDINGS)
        .map(|((avoided, preferred), occurrences)| json!({"avoided":avoided,"preferred":preferred,"occurrences":occurrences}))
        .collect()
}

/// The check's record as a validation run: report-only, so it always exits 0.
pub fn summary(findings: &[Value]) -> String {
    if findings.is_empty() {
        return "Terminology check: no avoided names in the added code and text.".into();
    }
    let lines: Vec<String> = findings
        .iter()
        .map(|f| {
            format!(
                "- \"{}\" used {} time(s); the project says \"{}\"",
                f["avoided"].as_str().unwrap_or(""),
                f["occurrences"],
                f["preferred"].as_str().unwrap_or("")
            )
        })
        .collect();
    format!(
        "Terminology check: {} avoided name(s) in the added code and text.\n{}",
        findings.len(),
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avoided_names_are_found_as_words_and_identifiers() {
        let vocabulary = json!([{"term":{"preferred":"Task","avoid":[{"name":"ticket","reason":"renamed"}]}},
            {"term":{"preferred":"Release cohort","avoid":[{"name":"tenant group"}]}}]);
        let added = "export function closeTicket(id) {}\n// move the ticket to done\nconst tenantGroupId = 1;\nconst task = 2;\n";
        let found = findings(&vocabulary, added);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0]["avoided"], "tenant group");
        assert_eq!(found[1]["avoided"], "ticket");
        assert_eq!(found[1]["preferred"], "Task");
        assert_eq!(found[1]["occurrences"], 2);
        assert!(summary(&found).contains("the project says \"Task\""));
        assert!(findings(&vocabulary, "const task = 1;").is_empty());
    }
}
