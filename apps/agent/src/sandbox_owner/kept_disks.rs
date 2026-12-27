//! What the owner tells people about replaced workspaces past their retention whose files no
//! successor holds. Nothing is deleted for it, and nobody has to act on it, so each is a
//! notice that opens no incident.
//!
//! - The sandbox is there: its disk is kept, and it is named (`workspace_disk_uncopied`).
//! - The sandbox is gone, or the owner could not look: whether a disk is left is unknown,
//!   as the owner can ask only for sandboxes (`workspace_disk_unchecked`).
//! - The provider says the volume no longer exists: nothing to look at, so no notice.
//!
//! An installation can hold thousands of such records (hosted, December 2026), so each kind
//! is one summary with the count, at most once a day, and each record is in one summary.
use super::{Owner, Record, cleanup, replaced_releases::gone};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long the first disk found waits for others, and how long a check must keep failing
/// before it is reported.
const COLLECT: Duration = Duration::from_secs(15 * 60);
/// The next summary of the same kind comes this much later at the earliest.
const AGAIN: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest list in one notice, in bytes: a notice carries 1024 characters.
const LISTED: usize = 650;
/// What the owner knows of a disk whose sandbox is there. No file is lost.
const NOT_COPIED: &str = "not copied into the new workspace; the old disk is kept";
/// What the owner knows of a disk whose sandbox it did not find.
const NOT_CHECKED: &str =
    "the sandbox is gone or could not be looked up, so whether a disk is left is not known";
/// Sandboxes in one journal line.
const JOURNALED: usize = 100;
/// Where a replaced record notes when its kept disk was reported, in Unix seconds.
const REPORTED: &str = "keptUncopiedReportedAt";
/// Where a replaced record notes when it was reported as unchecked, in Unix seconds. The
/// record stays: it is what names the disk, should one be left.
const UNCHECKED: &str = "diskUncheckedReportedAt";
/// Where a replaced record notes when the provider said that its volume no longer exists.
const NO_DISK: &str = "diskGoneAt";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Disk {
    /// Its sandbox is there, and so is the disk.
    Kept,
    /// Its sandbox is gone.
    SandboxGone,
    /// The provider did not answer.
    CheckFailed,
}

struct Noted {
    owner_key: String,
    disk: Disk,
    since: Instant,
}

/// The disks found and not reported yet, by their cleanup check.
#[derive(Default)]
pub(super) struct KeptDisks {
    noted: BTreeMap<String, Noted>,
    kept_reported: Option<Instant>,
    unchecked_reported: Option<Instant>,
}

impl KeptDisks {
    fn due(&self, unchecked: bool, now: Instant) -> bool {
        let last = if unchecked {
            self.unchecked_reported
        } else {
            self.kept_reported
        };
        last.is_none_or(|last| now.saturating_duration_since(last) >= AGAIN)
            && self
                .noted
                .values()
                .any(|noted| (noted.disk != Disk::Kept) == unchecked && waited(noted.since, now))
    }

    /// Ends the wait in which found disks are collected.
    #[cfg(test)]
    pub(super) fn age(&mut self) {
        for noted in self.noted.values_mut() {
            noted.since -= COLLECT;
        }
    }

    #[cfg(test)]
    pub(super) fn next_day(&mut self) {
        self.kept_reported = None;
        self.unchecked_reported = None;
    }
}

fn waited(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= COLLECT
}

/// Whether this record was reported as unchecked because its sandbox is gone. Nothing is
/// left to stop or to look up.
pub(super) fn settled(value: &Value) -> bool {
    gone(value) && value[UNCHECKED].is_u64()
}

/// A record whose retention starts again is reported again.
pub(super) fn forget_report(fields: &mut Map<String, Value>) {
    fields.remove(REPORTED);
    fields.remove(UNCHECKED);
}

/// The replaced sandboxes one summary is about, by project.
type Named = BTreeMap<String, Vec<String>>;

impl Owner {
    /// Notes what a check found of a disk past its retention, unless that was reported.
    pub(super) fn note_disk(&mut self, owner_key: &str, check_key: &str, disk: Disk) {
        let marker = if disk == Disk::Kept {
            REPORTED
        } else {
            UNCHECKED
        };
        let unreported = self.store.records.get(owner_key).is_some_and(|record| {
            record
                .replaced
                .iter()
                .any(|value| value[marker].is_null() && cleanup::is(record, value, check_key))
        });
        let noted = &mut self.kept_disks.noted;
        if !unreported {
            noted.remove(check_key);
        } else if noted.get(check_key).is_none_or(|noted| noted.disk != disk) {
            noted.insert(
                check_key.to_owned(),
                Noted {
                    owner_key: owner_key.to_owned(),
                    disk,
                    since: Instant::now(),
                },
            );
        }
    }

    /// Notes that the provider says this disk's volume no longer exists.
    pub(super) fn note_no_disk(&mut self, owner_key: &str, check_key: &str) {
        self.kept_disks.noted.remove(check_key);
        let marked = self.mark(owner_key, NO_DISK, |record, value| {
            value[NO_DISK].is_null() && cleanup::is(record, value, check_key)
        });
        match marked {
            Ok(names) if names.is_empty() => {}
            Ok(names) => self.journal_disks(
                "retained_workspace_without_disk",
                "its volume no longer exists",
                owner_key,
                &names,
            ),
            Err(error) => self.store.record(json!({"event":"retained_cleanup_pending",
                "error":format!("{error:#}")})),
        }
    }

    /// Reports the disks found once the first of them waited [`COLLECT`].
    pub(super) fn report_kept_disks(&mut self) {
        let now = Instant::now();
        if self.kept_disks.due(false, now) {
            let named = self.report(REPORTED, |noted| noted.disk == Disk::Kept);
            if !named.is_empty() {
                self.kept_disks.kept_reported = Some(now);
                let text = uncopied(&named);
                self.alerts.notice(
                    "workspace_disk_uncopied",
                    "installation",
                    &text,
                    count(&named),
                );
            }
        }
        if self.kept_disks.due(true, now) {
            let named = self.report(UNCHECKED, |noted| {
                noted.disk == Disk::SandboxGone
                    || (noted.disk == Disk::CheckFailed && waited(noted.since, now))
            });
            if !named.is_empty() {
                self.kept_disks.unchecked_reported = Some(now);
                let text = unchecked(&named);
                self.alerts.notice(
                    "workspace_disk_unchecked",
                    "installation",
                    &text,
                    count(&named),
                );
            }
        }
    }

    /// Marks and journals the noted disks `include` picks; the ones to tell people about.
    /// A report of gone sandboxes covers all of them, also those still in their retention,
    /// so that they do not come up one by one as they reach its end.
    fn report(&mut self, marker: &str, include: impl Fn(&Noted) -> bool) -> Named {
        let mut picked: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (check_key, noted) in &self.kept_disks.noted {
            if include(noted) {
                let checks = picked.entry(noted.owner_key.clone()).or_default();
                checks.push(check_key.clone());
            }
        }
        let unchecked = marker == UNCHECKED;
        let keys: Vec<String> = if unchecked {
            self.store.records.keys().cloned().collect()
        } else {
            picked.keys().cloned().collect()
        };
        let mut named = Named::new();
        for owner_key in keys {
            let checks = picked.remove(&owner_key).unwrap_or_default();
            let marked = self.mark(&owner_key, marker, |record, value| {
                value[marker].is_null()
                    && ((unchecked && cleanup::left_without_sandbox(record, value))
                        || checks
                            .iter()
                            .any(|check_key| cleanup::is(record, value, check_key)))
            });
            match marked {
                Ok(names) => {
                    for check_key in &checks {
                        self.kept_disks.noted.remove(check_key);
                    }
                    if names.is_empty() {
                        continue;
                    }
                    let (event, detail) = if unchecked {
                        ("retained_workspace_unchecked", NOT_CHECKED)
                    } else {
                        ("retained_workspace_uncopied_kept", NOT_COPIED)
                    };
                    self.journal_disks(event, detail, &owner_key, &names);
                    let project = owner_key.strip_prefix("workspace:").unwrap_or(&owner_key);
                    named.insert(project.to_owned(), names);
                }
                // Unmarked, it would be reported at every pass. The next one tries again.
                Err(error) => self.store.record(json!({"event":"retained_cleanup_pending",
                    "error":format!("{error:#}")})),
            }
        }
        named
    }

    /// Saves `marker` with the time on the replaced records `pick` chooses; their names. A
    /// mark that was not saved is not kept in memory either.
    fn mark(
        &mut self,
        owner_key: &str,
        marker: &str,
        pick: impl Fn(&Record, &Value) -> bool,
    ) -> anyhow::Result<Vec<String>> {
        let Some(record) = self.store.records.get(owner_key).cloned() else {
            return Ok(Vec::new());
        };
        let now = super::workspace::image::now();
        let mut names = Vec::new();
        let replaced = record
            .replaced
            .iter()
            .map(|value| {
                let mut value = value.clone();
                if pick(&record, &value) {
                    value[marker] = now.into();
                    names.push(value["name"].as_str().unwrap_or("unknown").to_owned());
                }
                value
            })
            .collect();
        if names.is_empty() {
            return Ok(names);
        }
        let saved = self
            .store
            .update(owner_key, |record| Record { replaced, ..record });
        if let Err(error) = saved {
            self.store.records.insert(owner_key.to_owned(), record);
            return Err(error);
        }
        Ok(names)
    }

    fn journal_disks(&self, event: &str, detail: &str, owner_key: &str, names: &[String]) {
        for names in names.chunks(JOURNALED) {
            self.store
                .record(json!({"event":event, "detail":detail, "copied":false,
                "subject":owner_key, "count":names.len(), "sandboxes":names,
                "days":cleanup::RETENTION.as_secs() / (24 * 60 * 60)}));
        }
    }
}

fn count(named: &Named) -> usize {
    named.values().map(Vec::len).sum()
}

/// Which sandboxes one notice is about, by project, at most `each` names for one, and where
/// the full list is.
fn listed(named: &Named, each: usize, event: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut length = 0;
    for (index, (project, names)) in named.iter().enumerate() {
        let mut part = format!("project {project}: ");
        let mut shown = 0;
        for name in names.iter().take(each) {
            if length + part.len() + name.len() > LISTED {
                break;
            }
            if shown > 0 {
                part.push_str(", ");
            }
            part.push_str(name);
            shown += 1;
        }
        if shown == 0 {
            parts.push(format!("and {} more projects", named.len() - index));
            break;
        }
        if shown < names.len() {
            part.push_str(&format!(" and {} more", names.len() - shown));
        }
        length += part.len();
        parts.push(part);
    }
    format!(
        "{}. Full list: event {event} in the sandbox owner's journal",
        parts.join("; ")
    )
}

fn uncopied(named: &Named) -> String {
    let days = cleanup::RETENTION.as_secs() / (24 * 60 * 60);
    format!(
        "{} disk(s) of replaced workspaces, older than {days} days: files {NOT_COPIED}. Nothing was deleted. Sandboxes: {}",
        count(named),
        listed(named, usize::MAX, "retained_workspace_uncopied_kept")
    )
}

fn unchecked(named: &Named) -> String {
    format!(
        "{} replaced workspace(s) whose files were not copied into the new workspace: {}. Nothing was deleted. Sandboxes: {}",
        count(named),
        NOT_CHECKED,
        listed(named, 3, "retained_workspace_unchecked")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_fits_a_notice_and_says_where_the_full_list_is() {
        let project = |n: usize| format!("{n:08}-0000-4000-8000-000000000000");
        let names = |count: usize| (0..count).map(|n| format!("tw-5805f6ae9d19-{n}")).collect();
        let few = Named::from([(project(1), names(2)), (project(2), names(1))]);
        assert!(
            uncopied(&few).contains(
                "Sandboxes: project 00000001-0000-4000-8000-000000000000: tw-5805f6ae9d19-0, \
                 tw-5805f6ae9d19-1; project 00000002-0000-4000-8000-000000000000: \
                 tw-5805f6ae9d19-0. Full list: event retained_workspace_uncopied_kept"
            ),
            "{}",
            uncopied(&few)
        );
        assert!(
            uncopied(&few).starts_with(
                "3 disk(s) of replaced workspaces, older than 7 days: files not copied into the \
                 new workspace; the old disk is kept. Nothing was deleted."
            ),
            "{}",
            uncopied(&few)
        );
        let one = Named::from([(project(1), names(815))]);
        assert!(unchecked(&one).starts_with("815 "));
        assert!(unchecked(&one).contains("tw-5805f6ae9d19-2 and 812 more. Full"));
        let many: Named = (0..300).map(|n| (project(n), names(40))).collect();
        for text in [uncopied(&one), uncopied(&many), unchecked(&many)] {
            assert!(text.contains(" more"), "{text}");
            assert!(text.chars().count() <= 1024, "{}", text.chars().count());
        }
    }
}
