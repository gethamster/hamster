//! Settings → Instance → Updates: the release the installation runs, its track and its
//! update policy, which the installation's administrators change through the updater.
use super::*;

pub(super) const PAGE: Page = Page {
    key: "updates",
    scope: Scope::Instance,
    label: "Installation updates",
    search_words: &[
        "release track",
        "update policy",
        "nightly",
        "check for updates",
        "release details",
        "installed release",
        "available release",
        "update status",
        "version",
        "upgrade",
        "releases",
        "updates",
    ],
    who: Who::InstallationAdministrator,
    router: crate::system_updates::router,
    read: "/api/v1/system/updates",
    fields: &[],
    also: &[],
    writes: &[
        Write {
            name: "check",
            router: crate::system_updates::router,
            method: Method::POST,
            path: "/api/v1/system/updates",
            send: Send::Fixed(Some(r#"{"action":"check"}"#)),
            offered: updates_check,
            extra: Extra {
                receipt: &["requestId"],
                ..Extra::NONE
            },
        },
        Write {
            name: "install",
            router: crate::system_updates::router,
            method: Method::POST,
            path: "/api/v1/system/updates",
            send: Send::Shown {
                request: r#"{"action":"install"}"#,
                shown: updates_available,
            },
            offered: updates_install,
            extra: Extra {
                receipt: &["requestId"],
                ..Extra::NONE
            },
        },
        Write {
            name: "track",
            router: crate::system_updates::router,
            method: Method::POST,
            path: "/api/v1/system/updates",
            send: Send::Form {
                form: r#"{"track":"general-release, early-release or developer-preview"}"#,
                fixed: Some(r#"{"action":"track"}"#),
                fits: any_fields,
                whole: true,
            },
            offered: updates_track,
            extra: Extra {
                receipt: &["requestId"],
                ..Extra::NONE
            },
        },
        Write {
            name: "automatic",
            router: crate::system_updates::router,
            method: Method::POST,
            path: "/api/v1/system/updates",
            send: Send::Fixed(Some(r#"{"action":"automatic"}"#)),
            offered: updates_automatic,
            extra: Extra {
                receipt: &["requestId"],
                ..Extra::NONE
            },
        },
        Write {
            name: "schedule",
            router: crate::system_updates::router,
            method: Method::POST,
            path: "/api/v1/system/updates",
            send: Send::Form {
                form: r#"{"schedule":"{\"enabled\": true to install nightly at minute_utc, false for manual updates, \"minute_utc\": the minute of the day in UTC, 0 to 1439}"}"#,
                fixed: Some(r#"{"action":"schedule"}"#),
                fits: any_fields,
                whole: true,
            },
            offered: updates_schedule,
            extra: Extra {
                receipt: &["requestId"],
                ..Extra::NONE
            },
        },
    ],
    withhold: &["/status/error"],
    hidden: None,
    reach: Reach::Grant,
    link: Link::Page(SettingsPage::InstanceUpdates),
};

/// The release track and the update policy show while the updater supports them and is idle.
fn updates_track(read: &Value) -> bool {
    updates_ready(read, "track")
}

fn updates_schedule(read: &Value) -> bool {
    updates_ready(read, "schedule")
}

/// Use automatic updates: the updater supports it and the policy isn't automatic already.
fn updates_automatic(read: &Value) -> bool {
    updates_ready(read, "automatic") && read["status"]["automatic_updates"] != true
}

/// Check for updates: the updater supports it and is neither busy nor waiting on recovery.
fn updates_check(read: &Value) -> bool {
    updates_ready(read, "check")
}

/// Download and install: the updater supports it, is ready, and shows a newer release.
fn updates_install(read: &Value) -> bool {
    let available = &read["status"]["available"];
    updates_ready(read, "install") && available.is_object() && available["no_change"] != true
}

/// The release the install button names: the one the page shows as available.
fn updates_available(read: &Value) -> Value {
    let available = &read["status"]["available"];
    json!({
        "release_id": available["release_id"],
        "catalog_sha256": available["catalog_sha256"],
    })
}

/// While recovery is required the page still offers the track and the policy; only checking
/// and installing wait for it.
fn updates_ready(read: &Value, action: &str) -> bool {
    let supported = read["supported_actions"]
        .as_array()
        .is_none_or(|actions| actions.iter().any(|supported| supported == action));
    let phase = read["status"]["phase"].as_str().unwrap_or_default();
    let recovering = phase == "recovery_required" && ["check", "install"].contains(&action);
    supported
        && read["pending"].is_null()
        && !recovering
        && !["checking", "downloading", "restarting", "verifying"].contains(&phase)
}
