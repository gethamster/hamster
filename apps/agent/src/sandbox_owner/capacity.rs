//! Count predecessors only after the provider confirmed their identity and stop.
//! Studio's replacement history includes allocations that no longer exist.
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Capacity {
    paused: BTreeSet<String>,
    subject: Option<String>,
    refusals: u32,
    retry: Option<Instant>,
}

impl Capacity {
    pub(super) fn observed(&mut self, id: &str, kept: bool) {
        if kept {
            self.paused.insert(id.to_owned());
        } else if self.paused.remove(id) {
            self.available();
        }
    }

    pub(super) fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    pub(super) fn available(&mut self) {
        self.subject = None;
        self.retry = None;
        self.refusals = 0;
    }

    /// One delay for the entire queue. Waking an existing sandbox needs no new disk.
    pub(super) fn refused(&mut self, key: &str, error: &anyhow::Error, now: Instant) -> bool {
        let known = self.subject.as_deref() == Some(key);
        if !(error.is::<Full>() || (known && error.is::<Unconfirmed>())) {
            if known {
                self.available();
            }
            return false;
        }
        self.subject = Some(key.to_owned());
        self.refusals = self.refusals.saturating_add(1);
        self.retry = Some(now + Duration::from_secs((5 << (self.refusals.min(4) - 1)).min(30)));
        true
    }

    pub(super) fn cooling(&self, now: Instant) -> bool {
        self.retry.is_some_and(|at| now < at)
    }

    pub(super) fn report(
        &mut self,
        now: Instant,
        records: &std::collections::BTreeMap<String, Record>,
    ) -> Value {
        // A retired thread takes its predecessors with it. A release sweep can also
        // discover a missing sandbox independently of the stop sweep.
        if !self.paused.is_empty() {
            let before = self.paused.len();
            let live: std::collections::HashSet<_> = records
                .values()
                .flat_map(|r| &r.replaced)
                .filter(|old| !replaced_releases::gone(old))
                .filter_map(|old| old["sandboxId"].as_str())
                .collect();
            self.paused.retain(|id| live.contains(id.as_str()));
            if self.paused.len() < before {
                self.available();
            }
        }
        json!({"paused":self.paused,"full":self.retry.is_some(),"cooling":self.cooling(now)})
    }
}

/// A quota refusal is different from a busy gateway, no node, or an exhausted
/// request allowance. Match before the gateway explanation is shortened for logs.
#[derive(Debug, PartialEq)]
pub(super) enum Full {
    Create,
    Disk,
}

impl std::fmt::Display for Full {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the workspace has no free sandbox places")
    }
}
impl std::error::Error for Full {}

#[derive(Debug)]
struct Unconfirmed;

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the gateway could not confirm the previous creation request")
    }
}

pub(super) fn creation_error(status: tonic::Status) -> anyhow::Error {
    let quota = matches!(
        status.code(),
        tonic::Code::Internal | tonic::Code::ResourceExhausted
    ) && status.message().contains("exceeded quota: ");
    let replay = status.code() == tonic::Code::FailedPrecondition
        && status
            .message()
            .contains("admitted but has no confirmed replayable success");
    let error = crate::openshell::rpc::status_error("OpenShell access returned", &status);
    if quota {
        error.context(Full::Create)
    } else if replay {
        error.context(Unconfirmed)
    } else {
        error
    }
}

pub(super) fn disk_wait() -> anyhow::Error {
    backoff::no_capacity("OpenShell disk allocation returned").context(Full::Disk)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFUSAL: &str = r#"create sandbox failed: ApiError: sandboxes.agents.x-k8s.io "tm-<name>" is forbidden: exceeded quota: sandbox-budget, requested: count/sandboxes.agents.x-k8s.io=1, used: count/sandboxes.agents.x-k8s.io=9, limited: count/sandboxes.agents.x-k8s.io=9: Forbidden"#;
    const REPLAY: &str = "request is admitted but has no confirmed replayable success; reconcile effects before starting a new request";

    #[test]
    fn a_replay_preserves_only_its_own_known_quota_refusal() {
        let now = Instant::now();
        let mut capacity = Capacity::default();
        let replay = creation_error(tonic::Status::failed_precondition(REPLAY));
        assert!(!capacity.refused("a", &replay, now));
        let long = REFUSAL.replace("<name>", &"x".repeat(350));
        assert!(capacity.refused("a", &creation_error(tonic::Status::internal(long)), now));
        assert!(!capacity.refused("b", &replay, now));
        assert!(capacity.refused("a", &replay, now));
        assert!(capacity.cooling(now + Duration::from_secs(9)));
        let forbidden = creation_error(tonic::Status::internal(
            "403 Forbidden: cannot create sandboxes",
        ));
        assert!(!capacity.refused("a", &forbidden, now));
        assert!(!capacity.cooling(now));
        assert!(!capacity.refused("a", &replay, now));
    }

    #[test]
    fn a_full_workspace_paces_the_queue_until_a_place_frees() {
        let error = creation_error(tonic::Status::internal(REFUSAL));
        let now = Instant::now();
        let mut capacity = Capacity::default();
        for seconds in [5, 10, 20, 30, 30] {
            assert!(capacity.refused("a", &error, now));
            assert!(capacity.cooling(now + Duration::from_secs(seconds - 1)));
            assert!(!capacity.cooling(now + Duration::from_secs(seconds)));
        }
        capacity.observed("old", true);
        capacity.observed("old", true);
        let mut records = std::collections::BTreeMap::new();
        records.insert(
            "workspace:p".into(),
            Record {
                replaced: vec![
                    json!({"sandboxId":"old"}),
                    json!({"sandboxId":"historical"}),
                ],
                ..Default::default()
            },
        );
        assert_eq!(capacity.report(now, &records)["paused"], json!(["old"]));
        capacity.observed("old", false);
        assert!(!capacity.cooling(now));
        assert_eq!(capacity.report(now, &records)["paused"], json!([]));
    }
}
