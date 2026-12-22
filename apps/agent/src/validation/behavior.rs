//! Optional, informational output of one comparison per managed check run.
//! A check must explicitly write its public comparison here. Never scan logs.
use serde_json::Value;
use std::io::{Read, Seek};
use tempfile::NamedTempFile;
use tokio::process::Command;

const MAX_BYTES: u64 = 64 * 1024;
const KEY: &str = "HAMSTER_BEHAVIOR_REPORT";

pub(super) fn prepare(command: &mut Command) -> Option<NamedTempFile> {
    command
        .env_remove(KEY)
        .env_remove("HAMSTER_VERDICT")
        .env_remove("VERDICT_REVIEW_OUTPUT");
    let binary = command.as_std().get_program().to_owned();
    let slot = NamedTempFile::new().ok()?;
    command
        .env(KEY, slot.path())
        .env("VERDICT_REVIEW_OUTPUT", slot.path())
        .env("HAMSTER_VERDICT", binary);
    Some(slot)
}

// The validation envelope accepts 32 levels. PostgreSQL JSONB also
// rejects NUL in both keys and values. Discard only the optional addition.
fn recordable(value: &Value, depth: usize) -> bool {
    depth <= 32
        && match value {
            Value::Object(items) => items
                .iter()
                .all(|(key, v)| !key.contains('\0') && recordable(v, depth + 1)),
            Value::Array(items) => items.iter().all(|v| recordable(v, depth + 1)),
            Value::String(s) => !s.contains('\0'),
            _ => true,
        }
}

pub(super) fn attach(slot: Option<NamedTempFile>, payload: &mut Value) {
    // Read the descriptor we created, never a replacement at the same path.
    let Some(mut slot) = slot else { return };
    let mut bytes = Vec::new();
    if slot.rewind().is_err()
        || slot.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
        || bytes.is_empty()
        || bytes.len() as u64 > MAX_BYTES
    {
        return;
    }
    let Ok(mut report) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    let Some(fields) = report.as_object_mut() else {
        return;
    };
    fields.retain(|k, _| {
        matches!(
            k.as_str(),
            "subjects"
                | "compared"
                | "changed"
                | "unchanged"
                | "differences"
                | "unresolved"
                | "limit_reached"
        )
    });
    if [
        "subjects",
        "compared",
        "changed",
        "unchanged",
        "differences",
        "unresolved",
    ]
    .iter()
    .all(|k| fields.contains_key(*k))
        // environment -> verdictPayload -> behavior
        && recordable(&report, 2)
        && payload.to_string().len() + report.to_string().len() + 32 <= 900_000
    {
        payload["behavior"] = report;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unrecordable_output_cannot_discard_the_required_result() {
        let mut cmd = Command::new("true");
        let mut deep = json!(0);
        for _ in 0..30 {
            deep = json!([deep]);
        }
        for input in [json!("a\0b"), json!({"key\0":42}), deep] {
            let slot = prepare(&mut cmd).unwrap();
            let sample = json!({"subjects":["a","b"],"compared":1,"changed":1,"unchanged":0,
                "differences":[{"input":input,"before":{"count":1},"after":{"count":2}}],"unresolved":[]});
            std::fs::write(slot.path(), sample.to_string()).unwrap();
            let expected = json!({"verdicts":[{"decision":"reject"}]});
            let mut payload = expected.clone();
            attach(Some(slot), &mut payload);
            assert_eq!(payload, expected);
        }
    }

    #[test]
    fn comparison_is_opt_in_and_cannot_replace_the_judgment() {
        let mut cmd = Command::new("true");
        let sample = json!({"subjects":["a","b"],"compared":0,"changed":0,"unchanged":0,
            "differences":[],"unresolved":[],"decision":"accept","groups":[]});
        let mut payload = json!({"verdicts":[{"decision":"reject"}]});
        for bytes in [vec![], b"invalid".to_vec(), vec![32; 65537]] {
            let slot = prepare(&mut cmd).unwrap();
            std::fs::write(slot.path(), bytes).unwrap();
            attach(Some(slot), &mut payload);
            assert!(payload.get("behavior").is_none());
        }
        let slot = prepare(&mut cmd).unwrap();
        std::fs::write(slot.path(), sample.to_string()).unwrap();
        attach(Some(slot), &mut payload);
        assert_eq!(payload["verdicts"][0]["decision"], "reject");
        assert_eq!(payload["behavior"]["subjects"], json!(["a", "b"]));
        assert!(payload["behavior"].get("decision").is_none());
        assert!(payload["behavior"].get("groups").is_none());
    }
}
