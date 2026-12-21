//! Optional observations from Verdict. Review data only. These records do not
//! participate in the decision, its counts, or eligibility to merge.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, Serialize)]
struct Comparison {
    #[serde(skip_serializing_if = "Option::is_none")]
    limit_reached: Option<bool>,
    subjects: [String; 2],
    compared: u64,
    changed: u64,
    unchanged: u64,
    differences: Vec<Difference>,
    unresolved: Vec<Unresolved>,
}
#[derive(Deserialize, Serialize)]
struct Difference {
    #[serde(skip_serializing_if = "Option::is_none")]
    variation: Option<String>,
    input: Value,
    before: Map<String, Value>,
    after: Map<String, Value>,
}
#[derive(Deserialize, Serialize)]
struct Unresolved {
    input: Value,
    reason: String,
}

/// A comparison belongs to the ordered pair, even when only the base moved.
/// Keep the complete observations for clients. Drop summaries inconsistent
/// with their rows and all fields outside the public comparison format.
pub fn comparison(raw: &Value, base: &str, head: &str) -> Option<Value> {
    if !raw.is_object() || base == head {
        return None;
    }
    let c: Comparison = serde_json::from_value(raw.clone()).ok()?;
    let revision = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !revision(base)
        || !revision(head)
        || c.subjects != [base, head]
        || c.compared > 1_000_000
        || c.compared == 0 && c.unresolved.is_empty()
        || c.changed.checked_add(c.unchanged)? != c.compared
        || c.changed != c.differences.len() as u64
    {
        return None;
    }
    let mut inputs = BTreeSet::new();
    for d in &c.differences {
        if d.before == d.after || !inputs.insert(d.input.to_string()) {
            return None;
        }
    }
    for item in &c.unresolved {
        if !matches!(
            item.reason.as_str(),
            "only_before" | "only_after" | "missing_or_inconsistent_output"
        ) || !inputs.insert(item.input.to_string())
        {
            return None;
        }
    }
    // Preserve every example for replay. Matching outputs alone cannot tell
    // us that two inputs belong together. Only combine a single varying
    // scalar field of the same type with the same exact output transition.
    let n = c.differences.len();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut seen = BTreeMap::new();
    for (index, row) in c.differences.iter().enumerate() {
        let field = row
            .input
            .as_object()
            .filter(|v| v.len() == 1)
            .and_then(|v| v.iter().next());
        let kind = match field.map(|(_, v)| v) {
            Some(Value::String(_)) => Some("string"),
            Some(Value::Number(_)) => Some("number"),
            Some(Value::Bool(_)) => Some("boolean"),
            _ => None,
        };
        let group = if let (Some((name, _)), Some(kind)) = (field, kind) {
            let key = serde_json::json!([name, kind, &row.before, &row.after]).to_string();
            *seen.entry(key).or_insert(groups.len())
        } else {
            groups.len()
        };
        if group == groups.len() {
            groups.push(Vec::new());
        }
        groups[group].push(index);
    }
    let mut report = serde_json::to_value(c).ok()?;
    // The byte budget covers observations, not questions generated here.
    // A second projection must preserve a valid report near the limit.
    if report.to_string().len() > 65_536 {
        return None;
    }
    // Read questions from the projection only. A producer cannot supply
    // instructions or turn a grouping into a contract or a merge decision.
    if groups.len() < n {
        report["review_groups"] = Value::Array(
            groups
                .into_iter()
                .map(|indices| serde_json::json!({"example_indices":indices}))
                .collect(),
        );
    }
    if n > 0 {
        report["proposals"] = Value::Array(
            (0..n)
                .map(|i| {
                    serde_json::json!({
                        "example_index": i, "question":"Which result should this input produce?"
                    })
                })
                .collect(),
        );
    }
    Some(report)
}
