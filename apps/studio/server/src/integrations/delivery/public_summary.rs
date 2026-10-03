//! Public Run evidence excludes Horde's owner-only execution inspection.
use serde_json::Value;

/// Preserve product and signed provenance contracts without publishing worker bindings.
/// Owning validation and Horde's private inspection continue using the raw summary.
pub(super) fn project(summary: &Value) -> Value {
    match summary.as_object() {
        Some(fields) => Value::Object(
            fields
                .iter()
                .filter(|(key, _)| key.as_str() != "execution")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        None => summary.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_summary_excludes_private_execution_and_preserves_exact_evidence() {
        let private = "PRIVATE_EXECUTION_SENTINEL";
        let summary = json!({
            "task":"run-1","project":"project-1","status":"succeeded","terminal":true,
            "objective":"Build the product","repo":"configured-repository",
            "branch":"horde/run-1","integrated_head":"commit-1","questions_pending":1,
            "execution":{"project":"project-1","queue":[{"reason":private}],
                "bindings":[{"attempt":private,"runtime":private,"account":private,
                    "profile":private,"credential_version":7,"isolation":private}]},
            "steps":[{"name":"build","kind":"command","state":"succeeded",
                "attempts":2,"accepted":true,"result":"Built","error":null}],
            "run":{"run_id":"run-1","tenant_id":"tenant-1","project_id":"project-1",
                "thread_id":"thread-1","brief_id":"brief-1","branch_ref":"refs/heads/horde/run-1",
                "commit_sha":"commit-1","head_commit_sha":"commit-1","head_sha":"commit-1",
                "checkpoint":{"current":false,"verified":true,"commit_sha":"accepted-commit",
                    "validation_id":"validation-1","validation":["cargo check"],
                    "attestation":{"algorithm":"hmac-sha256","payload_b64":"exact-signed-bytes",
                        "signature_hex":"exact-signature"}},
                "preview_pipeline":{"enabled":true,"phase":"ready","preview_id":"preview-1",
                    "artifact_digest":"image@sha256:digest"},
                "operational_observations":{"state":"healthy"},
                "reconciliation":{"state":"healthy"}},
            "delivery":{"outcome":"pr_ready","pr_url":"https://example.test/pr/1","reason":null},
            "delivery_skipped":null
        });
        let original = summary.clone();
        let public = project(&summary);
        assert!(public.get("execution").is_none());
        assert!(!public.to_string().contains(private));
        for (key, value) in summary.as_object().unwrap() {
            if key != "execution" {
                assert_eq!(&public[key], value, "public contract changed at {key}");
            }
        }
        assert_eq!(summary, original, "owning summary must remain intact");
        assert_eq!(project(&public), public, "projection must be stable");
    }

    #[test]
    fn public_summary_preserves_missing_summary_without_fabricating_status() {
        for value in [Value::Null, json!({"status":"waiting"})] {
            assert_eq!(project(&value), value);
        }
    }
}
