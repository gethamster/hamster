//! Settings pages an agent connection reaches through each page's own routes, as its
//! person: one row per page, and no second copy of what a page shows or who may open it.
//! The page's route answers exactly as it answers that person in the browser; this file
//! fills the organization and project from the connection, keeps secret values out of the
//! answer, keeps whole-organization pages from connections limited to some projects, and
//! audits each change.
use crate::{
    AppState,
    error::{AppError, AppResult},
    system_mcp::links::{ProjectSettingsPage, SettingsPage},
};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use studio_identity::{
    agent_access::Grant,
    settings::{Authority, Caller, Scope, Target},
};
use tower::ServiceExt;
use uuid::Uuid;

mod updates;

pub(super) struct Page {
    pub(super) key: &'static str,
    pub(super) scope: Scope,
    pub(super) label: &'static str,
    pub(super) search_words: &'static [&'static str],
    who: Who,
    router: fn() -> Router<AppState>,
    /// The page's own read, a GET whose `{org}` and `{project}` come from the connection.
    read: &'static str,
    /// The read's top-level fields this page shows, when it shows only part of a shared read.
    fields: &'static [&'static str],
    /// Further reads the page shows beside the first, each under its name in the value.
    also: &'static [Also],
    writes: &'static [Write],
    /// Fields of the read the page shows the person but keeps from agents, as JSON pointers
    /// where `*` stands for every element of an array.
    withhold: &'static [&'static str],
    /// What else the page leaves off screen in the state its read reports.
    hidden: Option<fn(&mut Value)>,
    reach: Reach,
    link: Link,
}

/// Another of the page's reads, run as the person beside the first. The page still shows the
/// rest when this one is refused, unavailable or unreadable, and so does the entry, with `null`
/// here. A read that needs a fresh sign-in sends the person to the page, and any other failure
/// fails the entry.
struct Also {
    name: &'static str,
    loads: Loads,
    router: fn() -> Router<AppState>,
    read: &'static str,
    fields: &'static [&'static str],
}

enum Loads {
    WithPage,
    /// The read signs in as the installation's own service for the project's repository. A 401
    /// means that sign-in isn't set up here and a 400 that the project has no repository, so
    /// this part of the page stays empty.
    AsService,
    /// A panel the page loads once what it already shows calls for it. When it fails, for any
    /// reason, the rest of the page and its changes stay.
    Once(fn(&Value) -> bool),
}

/// A change the page makes through its own write route, as the page's control sends it.
struct Write {
    name: &'static str,
    router: fn() -> Router<AppState>,
    method: Method,
    path: &'static str,
    send: Send,
    /// Whether the page, as its read shows it, shows this change's control to the person now.
    offered: fn(&Value) -> bool,
    extra: Extra,
}

/// What a few changes check or pass on beyond the page's own rules; most need none of it.
struct Extra {
    /// Why a choice, form or confirmed button stays with the person, such as one that changes
    /// their own access or the connection's, from the page as it reads now and the fields sent.
    own: Option<fn(&Value, &serde_json::Map<String, Value>, &Grant) -> Option<&'static str>>,
    /// Whether the change can alter access on any project, so only a connection covering every
    /// project in the organization may make it, though the page itself reads more narrowly.
    whole_organization: bool,
    /// An action on the organization the change needs that the page's read doesn't show, such
    /// as moving a project, checked as the person when the change is offered and when it runs.
    organization_action: Option<&'static str>,
    /// Top-level fields of the route's own answer that the change passes on beside the page as
    /// it reads now, such as the id of a request the route accepted. Never the whole answer.
    receipt: &'static [&'static str],
    /// The page of the thing the change was made to, from Studio's origin and the route's own
    /// answer, passed on as `url`.
    link: Option<fn(&str, &Value) -> Option<String>>,
    /// Whether the route's own answer says something changed, for a route that can succeed and
    /// change nothing.
    changed: fn(&Value) -> bool,
}

impl Extra {
    const NONE: Self = Self {
        own: None,
        whole_organization: false,
        organization_action: None,
        receipt: &[],
        link: None,
        changed: |_| true,
    };
}

enum Send {
    /// A button: one fixed request, and the agent sends no value. The change reads the page
    /// again and acts only while the page still offers the button.
    Fixed(Option<&'static str>),
    /// A form: the agent sends the JSON object the page's form sends, shaped as `form` shows.
    /// With `whole`, it sends every field `form` names and no other, so a field left out can't
    /// fall to the route's default; otherwise at least one of them, and the route keeps the
    /// rest, as the page's own save does, and the body goes to the route as sent. For a whole
    /// form, `fixed` holds what the page itself sends laid over the agent's fields, and a field
    /// named in the path's `{name}` goes there and not into the body. The connection alone fills
    /// `{org}` and `{project}`. The change reads the page again and acts only while the page
    /// still offers it and `fits` finds the fields among what it shows. The route checks the fields as
    /// it checks the page's own save, and as there, the last save wins unless the form sends the
    /// version it was filled in from. It runs in-process,
    /// outside the HTTP stack's per-address limit and with no browser session, so a route that
    /// needs either can't be a form.
    Form {
        form: &'static str,
        fixed: Option<&'static str>,
        fits: fn(&Value, &serde_json::Map<String, Value>) -> bool,
        whole: bool,
    },
    /// A button whose request carries what the page shows beside it, such as the release an
    /// install button names. The read lists `shown` under `forms`; the agent sends it back as the
    /// person confirmed it. The change reads the page again and sends `request` with it only
    /// while the page still offers the button and still shows exactly that.
    Shown {
        request: &'static str,
        shown: fn(&Value) -> Value,
    },
    /// A button the page shows beside each of several items, such as Disconnect beside each
    /// account. The agent sends `{name: id}` with the id of the item the person chose, as
    /// `form` says. The change reads the page again and acts only while the page still offers
    /// the button beside that item, putting the id into the path's `{name}`. It sends a body only
    /// when `request` names one.
    Choice {
        form: &'static str,
        name: &'static str,
        ids: fn(&Value) -> Vec<Value>,
        /// The body the button sends, with the form's other fields, such as the revision the
        /// person saw, added to it.
        request: Option<&'static str>,
    },
}

/// Disconnect shows beside each GitHub account the organization connected.
fn github_accounts(read: &Value) -> Vec<Value> {
    read["installations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|installation| installation["id"].clone())
        .collect()
}

/// The accounts and their Disconnect buttons show while the organization's GitHub App works.
fn github_accounts_shown(read: &Value) -> bool {
    read["configured"] == true && !github_accounts(read).is_empty()
}

/// The Built-in Git picker shows while Built-in Git is available and the project has repositories in it.
fn our_git_selectable(read: &Value) -> bool {
    read["ourGitAvailable"] == true
        && read["ourGitRepositories"]
            .as_array()
            .is_some_and(|repositories| !repositories.is_empty())
}

/// The hand-off's Turn off shows to a manager while a member's hand-off is on.
fn handoff_turn_off(read: &Value) -> bool {
    let handoff = &read["handoff"];
    handoff["canManage"] == true && handoff["on"] == true && handoff["operator"] == false
}

/// Start work's switch shows only to the member who turned the hand-off on, and it can be
/// switched off while it is on.
fn handoff_start_work_on(read: &Value) -> bool {
    read["handoff"]["canStartWork"] == true && read["handoff"]["startWork"] == true
}

/// Repositories whose GitHub intake is on, paused ones included, each with its switch.
fn github_intake_enabled(read: &Value) -> impl Iterator<Item = &Value> {
    read["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|repository| repository["enabled"] == true)
}

/// GitHub intake's switch shows to a manager beside each repository.
fn github_intake_on(read: &Value) -> bool {
    read["canManage"] == true && github_intake_enabled(read).next().is_some()
}

/// The repository's intake is on, and the routes sent are the ones the page shows for it.
fn github_intake_on_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    github_intake_enabled(read).any(|repository| {
        Some(&repository["repositoryId"]) == fields.get("repositoryId")
            && Some(&repository["routes"]) == fields.get("routes")
    })
}

/// Use provider and Disconnect, as each Inference connections page shows them.
const INFERENCE_CONNECTION_WRITES: &[Write] = &[
    Write {
        name: "use",
        router: crate::providers::router,
        method: Method::POST,
        path: "/api/v1/providers/{connection}",
        send: Send::Choice {
            form: r#"{"connection":"required: the id of a connection the person chose to use","revision":"required: that connection's revision as the read shows it"}"#,
            name: "connection",
            ids: inference_selectable,
            request: Some(r#"{"action":"select"}"#),
        },
        offered: inference_select_offered,
        extra: Extra::NONE,
    },
    Write {
        name: "disconnect",
        router: crate::providers::router,
        method: Method::POST,
        path: "/api/v1/providers/{connection}",
        send: Send::Choice {
            form: r#"{"connection":"required: the id of the connection the person confirmed disconnecting; this can't be undone","revision":"required: that connection's revision as the read shows it"}"#,
            name: "connection",
            ids: inference_revocable,
            request: Some(r#"{"action":"revoke"}"#),
        },
        offered: inference_revoke_offered,
        extra: Extra::NONE,
    },
];

/// Settings and Disconnect beside each build provider. Adding one carries its credentials and
/// stays with the person.
const BUILD_PROVIDER_WRITES: &[Write] = &[
    Write {
        name: "capacity",
        router: crate::providers::infrastructure::router,
        method: Method::PUT,
        path: "/api/v1/infrastructure/builds/{connection}",
        send: Send::Form {
            form: r#"{"connection":"the id of an active connection in connections","revision":"that connection's revision as the read shows it","concurrency":"concurrent jobs, 1 to 32","platforms":"the whole list of target platforms: linux/amd64, linux/arm64, and darwin/arm64 for a native worker"}"#,
            fixed: None,
            fits: active_infrastructure_fits,
            whole: true,
        },
        offered: infrastructure_active,
        extra: Extra::NONE,
    },
    Write {
        name: "disconnect",
        router: crate::providers::infrastructure::router,
        method: Method::POST,
        path: "/api/v1/infrastructure/builds/{connection}/revoke",
        send: Send::Choice {
            form: INFRASTRUCTURE_DISCONNECT,
            name: "connection",
            ids: infrastructure_disconnectable,
            request: Some("{}"),
        },
        offered: infrastructure_disconnect_offered,
        extra: Extra::NONE,
    },
];

/// Disconnect beside each network. Adding one carries its address and key and stays with the
/// person.
const NETWORK_WRITES: &[Write] = &[Write {
    name: "disconnect",
    router: crate::providers::infrastructure::router,
    method: Method::POST,
    path: "/api/v1/infrastructure/networks/{connection}/revoke",
    send: Send::Choice {
        form: r#"{"connection":"required: the id of the network the person confirmed disconnecting, after you told them build providers using it stop being available for new builds; this can't be undone","revision":"required: that network's revision as the read shows it"}"#,
        name: "connection",
        ids: infrastructure_disconnectable,
        request: Some("{}"),
    },
    offered: infrastructure_disconnect_offered,
    extra: Extra::NONE,
}];

const INFRASTRUCTURE_DISCONNECT: &str = r#"{"connection":"required: the id of the connection the person confirmed disconnecting; this can't be undone","revision":"required: that connection's revision as the read shows it"}"#;

fn infrastructure_ids(read: &Value, shown: fn(&Value) -> bool) -> Vec<Value> {
    read["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|connection| shown(connection))
        .map(|connection| connection["id"].clone())
        .collect()
}

/// Settings shows beside each active build provider.
fn infrastructure_active(read: &Value) -> bool {
    !infrastructure_ids(read, |connection| connection["state"] == "active").is_empty()
}

fn active_infrastructure_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    fields.get("connection").is_some_and(|id| {
        infrastructure_ids(read, |connection| connection["state"] == "active").contains(id)
    })
}

/// Disconnect shows beside each connection the installation didn't provide, until its
/// disconnect starts.
fn infrastructure_disconnectable(read: &Value) -> Vec<Value> {
    infrastructure_ids(read, |connection| {
        connection["configuration"]["builtIn"] != true && connection["state"] != "revoking"
    })
}

fn infrastructure_disconnect_offered(read: &Value) -> bool {
    !infrastructure_disconnectable(read).is_empty()
}

/// Add business unit, as the Business units page shows it.
const UNIT_WRITES: &[Write] = &[Write {
    name: "add",
    router: crate::authz::router,
    method: Method::POST,
    path: "/api/v1/admin/organizations/{org}/units",
    send: Send::Form {
        form: r#"{"name":"the business unit's name","parentId":"an id from units for its parent, or null for the organization"}"#,
        fixed: None,
        fits: unit_parent_fits,
        whole: true,
    },
    offered: always,
    extra: Extra::NONE,
}];

/// Projects with no repository yet, beside which the page shows Connect a repository.
fn unconnected_projects(read: &Value) -> Vec<Value> {
    read["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|project| project["executionConfigured"] == false && project["archived"] != true)
        .map(|project| project["id"].clone())
        .collect()
}

/// Rename beside each project, as the Projects page shows it, and Connect a repository beside
/// each one without. The version keeps a rename from replacing a name someone else just gave.
const PROJECT_WRITES: &[Write] = &[
    Write {
        name: "rename",
        router: crate::authz::router,
        method: Method::PUT,
        path: "/api/v1/admin/organizations/{org}/projects/{resource}",
        send: Send::Form {
            form: r#"{"resource":"the id of a project in projects","name":"its new name, at most 200 characters and not another project's; its links stay the same","expectedVersion":"that project's version as the read shows it"}"#,
            fixed: None,
            fits: |read, fields| {
                fields
                    .get("resource")
                    .is_some_and(|project| ids_in(read, "projects").contains(project))
            },
            whole: true,
        },
        offered: |read| !ids_in(read, "projects").is_empty(),
        extra: Extra {
            receipt: &["previousName", "name"],
            link: Some(|origin, renamed| {
                let project = renamed["id"].as_str()?.parse().ok()?;
                Some(ProjectSettingsPage::Source.url(origin, project))
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "connect",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/projects/{resource}/connection",
        send: Send::Form {
            form: r#"{"resource":"the id of a project in projects whose executionConfigured is false","repositoryId":"an id from repositories. Confirm it with the person: a connected project can't be moved to another repository here"}"#,
            fixed: None,
            fits: |read, fields| {
                fields
                    .get("resource")
                    .is_some_and(|project| unconnected_projects(read).contains(project))
                    && fields
                        .get("repositoryId")
                        .is_some_and(|repository| ids_in(read, "repositories").contains(repository))
            },
            whole: true,
        },
        offered: |read| {
            !unconnected_projects(read).is_empty() && !ids_in(read, "repositories").is_empty()
        },
        extra: Extra::NONE,
    },
];

/// Add group, as the Groups page shows it, and Add person and Remove beside each person in a
/// group.
const GROUP_WRITES: &[Write] = &[
    Write {
        name: "add",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/groups",
        send: Send::Form {
            form: r#"{"name":"the group's name"}"#,
            fixed: None,
            fits: new_group_name,
            whole: true,
        },
        offered: always,
        extra: Extra::NONE,
    },
    GROUP_MEMBER_ADD,
    GROUP_MEMBER_REMOVE,
];

/// Add role, as the Roles page shows it. Editing a role changes what its holders can do and
/// isn't here.
const ROLE_WRITES: &[Write] = &[Write {
    name: "add",
    router: crate::authz::router,
    method: Method::POST,
    path: "/api/v1/admin/organizations/{org}/roles",
    send: Send::Form {
        form: r#"{"name":"the role's name","actions":"the actions it allows, from actions"}"#,
        fixed: None,
        fits: any_fields,
        whole: true,
    },
    offered: always,
    extra: Extra::NONE,
}];

const GROUP_MEMBER_ADD: Write = Write {
    name: "add-member",
    router: crate::authz::router,
    method: Method::POST,
    path: "/api/v1/admin/organizations/{org}/groups/{group}/members",
    send: Send::Form {
        form: r#"{"group":"an id from groups","userId":"the id of an active member, from the People page's members, who isn't in that group yet; they get the access the group gives"}"#,
        fixed: Some(r#"{"remove":false}"#),
        fits: not_in_group,
        whole: true,
    },
    offered: has_group,
    extra: Extra {
        own: Some(|_, fields, grant| {
            same_person(fields.get("userId"), grant).then_some(OWN_ACCESS)
        }),
        whole_organization: true,
        ..Extra::NONE
    },
};

fn has_group(read: &Value) -> bool {
    !ids_in(read, "groups").is_empty()
}

fn not_in_group(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let (Some(group), Some(user)) = (fields.get("group"), fields.get("userId")) else {
        return false;
    };
    let canonical = user
        .as_str()
        .is_some_and(|text| Uuid::parse_str(text).is_ok_and(|id| id.to_string() == text));
    ids_in(read, "groups").contains(group)
        && canonical
        && !group_members(read, group).any(|member| member["id"] == *user)
}

const GROUP_MEMBER_REMOVE: Write = Write {
    name: "remove-member",
    router: crate::authz::router,
    method: Method::POST,
    path: "/api/v1/admin/organizations/{org}/groups/{group}/members",
    send: Send::Form {
        form: r#"{"group":"an id from groups","userId":"the id of a person in that group's members the person confirmed removing; they lose the access the group gives them"}"#,
        fixed: Some(r#"{"remove":true}"#),
        fits: in_group,
        whole: true,
    },
    offered: group_has_members,
    extra: Extra {
        own: Some(|_, fields, grant| {
            same_person(fields.get("userId"), grant).then_some(OWN_ACCESS)
        }),
        whole_organization: true,
        ..Extra::NONE
    },
};

fn group_members<'a>(read: &'a Value, group: &Value) -> impl Iterator<Item = &'a Value> {
    read["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |shown| shown["id"] == *group)
        .flat_map(|shown| shown["members"].as_array().into_iter().flatten())
}

fn group_has_members(read: &Value) -> bool {
    ids_in(read, "groups")
        .iter()
        .any(|group| group_members(read, group).next().is_some())
}

fn in_group(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let (Some(group), Some(user)) = (fields.get("group"), fields.get("userId")) else {
        return false;
    };
    group_members(read, group).any(|member| member["id"] == *user)
}

/// Suspend or Restore beside each member, and in a member's Change role panel: Save workspace
/// role, Set project role and Remove beside each project role.
const PEOPLE_WRITES: &[Write] = &[
    Write {
        name: "suspend",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/members/{member}",
        send: Send::Choice {
            form: r#"{"member":"the id of an active member in members the person confirmed suspending; they lose their access to this organization at once"}"#,
            name: "member",
            ids: active_members,
            request: Some(r#"{"active":false}"#),
        },
        offered: has_active_member,
        extra: Extra {
            own: Some(|_, fields, grant| {
                same_person(fields.get("member"), grant).then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "restore",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/members/{member}",
        send: Send::Choice {
            form: r#"{"member":"the id of a suspended member in members the person confirmed restoring; their access comes back"}"#,
            name: "member",
            ids: suspended_members,
            request: Some(r#"{"active":true}"#),
        },
        offered: has_suspended_member,
        extra: Extra {
            own: Some(|_, fields, grant| {
                same_person(fields.get("member"), grant).then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "set-workspace-role",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/grants",
        send: Send::Form {
            form: r#"{"subjectId":"the id of an active member in members who isn't a guest","roleId":"an id from tiers other than their access.tier.roleId; where the account site sets their role (access.accountSite admin is tier 3, member is tier 2), only that tier or lower"}"#,
            fixed: Some(r#"{"resourceId":"{org}","subjectType":"user"}"#),
            fits: workspace_role_fits,
            whole: true,
        },
        offered: has_role_holder,
        extra: Extra {
            own: Some(|_, fields, grant| {
                same_person(fields.get("subjectId"), grant).then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "reset-workspace-role",
        router: crate::authz::router,
        method: Method::DELETE,
        path: "/api/v1/admin/organizations/{org}/grants/{grant}",
        send: Send::Choice {
            form: r#"{"grant":"the access.tier.grantId of a member whose access.tier.source is role and whose account site sets their role; they get the account site's role back, which can be higher"}"#,
            name: "grant",
            ids: workspace_roles_set_here,
            request: None,
        },
        offered: has_workspace_role_set_here,
        extra: Extra {
            own: Some(|read, fields, grant| {
                same_person(workspace_role_holder(read, fields).as_ref(), grant)
                    .then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "set-project-role",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/grants",
        send: Send::Form {
            form: r#"{"resourceId":"an id from projects","subjectId":"the id of an active member in members who isn't a guest","roleId":"an id from tiers, at most the tier the account site sets for them; it replaces their workspace role on that project"}"#,
            fixed: Some(r#"{"subjectType":"user"}"#),
            fits: project_role_fits,
            whole: true,
        },
        offered: has_role_holder,
        extra: Extra {
            own: Some(|_, fields, grant| {
                same_person(fields.get("subjectId"), grant).then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "remove-project-role",
        router: crate::authz::router,
        method: Method::DELETE,
        path: "/api/v1/admin/organizations/{org}/grants/{grant}",
        send: Send::Choice {
            form: r#"{"grant":"a grantId from a member's access.projects the person confirmed removing; on that project the member then has their workspace role"}"#,
            name: "grant",
            ids: project_role_grants,
            request: None,
        },
        offered: has_project_role,
        extra: Extra {
            own: Some(|read, fields, grant| {
                same_person(project_role_holder(read, fields).as_ref(), grant).then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
];

/// Set project role's picker names each project; the entry also marks an archived one.
fn project_names(read: &mut Value) {
    for project in read["projects"].as_array_mut().into_iter().flatten() {
        if let Some(project) = project.as_object_mut() {
            project.retain(|name, value| {
                matches!(name.as_str(), "id" | "name") || (name == "archived" && *value == true)
            });
        }
    }
}

fn suspended_members(read: &Value) -> Vec<Value> {
    read["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|member| member["active"] == false)
        .map(|member| member["id"].clone())
        .collect()
}

fn has_suspended_member(read: &Value) -> bool {
    !suspended_members(read).is_empty()
}

/// Members whose Change role panel shows: active, not guests, while the page lists roles.
fn role_holders(read: &Value) -> Vec<&Value> {
    if read["tiers"].as_array().is_none_or(Vec::is_empty) {
        return Vec::new();
    }
    read["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|member| {
            member["active"] == true && member["kind"] != "guest" && member["access"].is_object()
        })
        .collect()
}

fn has_role_holder(read: &Value) -> bool {
    !role_holders(read).is_empty()
}

fn role_holder<'a>(read: &'a Value, id: Option<&Value>) -> Option<&'a Value> {
    let id = id?;
    role_holders(read)
        .into_iter()
        .find(|member| member["id"] == *id)
}

/// The highest tier the account site lets this page give the member, if it sets one.
fn account_site_tier(member: &Value) -> Option<i64> {
    match member["access"]["accountSite"].as_str()? {
        "admin" => Some(3),
        "member" => Some(2),
        _ => None,
    }
}

/// The tier the page offers the member, by role id.
fn offered_tier(read: &Value, member: &Value, role: Option<&Value>) -> Option<i64> {
    let role = role?;
    let tier = read["tiers"]
        .as_array()?
        .iter()
        .find(|tier| tier["id"] == *role)?["tier"]
        .as_i64()?;
    account_site_tier(member)
        .is_none_or(|ceiling| tier <= ceiling)
        .then_some(tier)
}

/// Save workspace role, except where choosing the account site's own role removes the role set
/// here instead.
fn workspace_role_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let Some(member) = role_holder(read, fields.get("subjectId")) else {
        return false;
    };
    let current = &member["access"]["tier"];
    let Some(tier) = offered_tier(read, member, fields.get("roleId")) else {
        return false;
    };
    fields.get("roleId") != Some(&current["roleId"])
        && !(current["source"] == "role" && account_site_tier(member) == Some(tier))
}

fn project_role_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let Some(member) = role_holder(read, fields.get("subjectId")) else {
        return false;
    };
    fields
        .get("resourceId")
        .is_some_and(|project| ids_in(read, "projects").contains(project))
        && offered_tier(read, member, fields.get("roleId")).is_some()
}

fn workspace_role_set_here(member: &Value) -> Option<Value> {
    let access = &member["access"];
    (access["tier"]["source"] == "role" && account_site_tier(member).is_some())
        .then(|| access["tier"]["grantId"].clone())
}

fn workspace_roles_set_here(read: &Value) -> Vec<Value> {
    role_holders(read)
        .into_iter()
        .filter_map(workspace_role_set_here)
        .collect()
}

fn has_workspace_role_set_here(read: &Value) -> bool {
    !workspace_roles_set_here(read).is_empty()
}

fn workspace_role_holder(read: &Value, fields: &serde_json::Map<String, Value>) -> Option<Value> {
    let grant = fields.get("grant")?;
    role_holders(read)
        .into_iter()
        .find(|member| workspace_role_set_here(member).as_ref() == Some(grant))
        .map(|member| member["id"].clone())
}

fn active_members(read: &Value) -> Vec<Value> {
    read["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|member| member["active"] == true)
        .map(|member| member["id"].clone())
        .collect()
}

fn has_active_member(read: &Value) -> bool {
    !active_members(read).is_empty()
}

fn project_roles(member: &Value) -> Vec<Value> {
    member["access"]["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|role| role["grantId"].clone())
        .collect()
}

/// Change role shows for an active member who isn't a guest, while the page lists roles.
fn project_role_grants(read: &Value) -> Vec<Value> {
    if read["tiers"].as_array().is_none_or(Vec::is_empty) {
        return Vec::new();
    }
    read["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|member| member["active"] == true && member["kind"] != "guest")
        .flat_map(project_roles)
        .collect()
}

fn has_project_role(read: &Value) -> bool {
    !project_role_grants(read).is_empty()
}

fn project_role_holder(read: &Value, fields: &serde_json::Map<String, Value>) -> Option<Value> {
    let grant = fields.get("grant")?;
    read["members"]
        .as_array()?
        .iter()
        .find(|member| project_roles(member).contains(grant))
        .map(|member| member["id"].clone())
}

/// Add access, Change inheritance and Change parent, and Revoke beside each grant made on the
/// project itself that the person can revoke.
const ACCESS_WRITES: &[Write] = &[
    Write {
        name: "share",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/grants",
        send: Send::Form {
            form: r#"{"subjectType":"user or group","subjectId":"for user, an id from members; for group, an id from groups","roleId":"an id from tiers or roles with canGrant true; a tier replaces the person's workspace role on this project","effect":"allow, or deny to override other allowed permissions here and below; a tier is always allow","delegable":"true to allow further sharing of these permissions; a tier is always false","expiresAt":"an ISO 8601 time in the future, or null"}"#,
            fixed: Some(r#"{"resourceId":"{project}"}"#),
            fits: share_fits,
            whole: true,
        },
        offered: can_share,
        extra: Extra {
            own: Some(|_, fields, grant| {
                (fields.get("subjectType") == Some(&json!("user"))
                    && same_person(fields.get("subjectId"), grant))
                .then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
    Write {
        name: "inheritance",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/resources/{project}/access",
        send: Send::Form {
            form: r#"{"private":"true to stop inheriting allowed permissions from the parent (direct access and participants remain, parent denials still apply), false to inherit them again; the opposite of access.resource.private"}"#,
            fixed: None,
            fits: |read, fields| {
                fields.get("private").and_then(Value::as_bool)
                    == read["access"]["resource"]["private"]
                        .as_bool()
                        .map(|private| !private)
            },
            whole: true,
        },
        offered: |read| read["access"]["canChangeInheritance"] == true,
        extra: Extra {
            own: Some(private_without_own_access),
            ..Extra::NONE
        },
    },
    Write {
        name: "move",
        router: crate::authz::router,
        method: Method::POST,
        path: "/api/v1/admin/organizations/{org}/resources/{project}/parent",
        send: Send::Form {
            form: r#"{"parentId":"an id from resources of kind organization or business_unit; inherited permissions and denials follow the new parent"}"#,
            fixed: None,
            fits: |read, fields| {
                fields
                    .get("parentId")
                    .is_some_and(|parent| project_parents(read).contains(parent))
            },
            whole: true,
        },
        offered: |read| read["access"]["resource"].is_object() && !project_parents(read).is_empty(),
        extra: Extra {
            organization_action: Some("manage_org"),
            ..Extra::NONE
        },
    },
    Write {
        name: "revoke",
        router: crate::authz::router,
        method: Method::DELETE,
        path: "/api/v1/admin/organizations/{org}/grants/{grant}",
        send: Send::Choice {
            form: r#"{"grant":"the id of a grant in access.grants with canRevoke true and depth 0 that the person confirmed revoking"}"#,
            name: "grant",
            ids: revocable_grants,
            request: None,
        },
        offered: has_revocable_grant,
        extra: Extra {
            own: Some(|read, fields, grant| {
                same_person(grant_person(read, fields).as_ref(), grant).then_some(OWN_ACCESS)
            }),
            ..Extra::NONE
        },
    },
];

/// Add access shows while the page lists a role the person can give and someone to give it to.
fn share_roles(read: &Value) -> Vec<&Value> {
    let tiers = read["tiers"].as_array().into_iter().flatten();
    let custom = read["roles"].as_array().into_iter().flatten();
    tiers
        .chain(custom)
        .filter(|role| role["canGrant"] == true)
        .collect()
}

fn share_people(read: &Value) -> Vec<Value> {
    read["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|member| member["active"] == true && member["kind"] != "guest")
        .map(|member| member["id"].clone())
        .collect()
}

fn can_share(read: &Value) -> bool {
    read["access"]["resource"].is_object()
        && !share_roles(read).is_empty()
        && (!share_people(read).is_empty() || has_group(read))
}

fn share_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let subject = fields.get("subjectId").unwrap_or(&Value::Null);
    let subject_shown = match fields.get("subjectType").and_then(Value::as_str) {
        Some("user") => share_people(read).contains(subject),
        Some("group") => ids_in(read, "groups").contains(subject),
        _ => false,
    };
    let Some(role) = share_roles(read)
        .into_iter()
        .find(|role| Some(&role["id"]) == fields.get("roleId"))
    else {
        return false;
    };
    let effect = fields.get("effect").and_then(Value::as_str);
    let delegable = fields.get("delegable").and_then(Value::as_bool);
    let terms = if role["tier"].is_number() {
        effect == Some("allow") && delegable == Some(false)
    } else {
        matches!(effect, Some("allow" | "deny"))
            && delegable.is_some()
            && !project_grants(read).any(|grant| {
                grant["depth"] == 0
                    && grant["source"] == "explicit"
                    && Some(&grant["subject_type"]) == fields.get("subjectType")
                    && Some(&grant["subject_id"]) == fields.get("subjectId")
                    && grant["role_id"] == role["id"]
                    && grant["effect"].as_str() == effect
            })
    };
    let expiry = fields
        .get("expiresAt")
        .is_some_and(|expiry| expiry.is_null() || expiry.is_string());
    subject_shown && terms && expiry
}

/// Making the project private takes away what its parents give, so the person keeps their
/// access only through a direct grant that lets them manage it.
fn private_without_own_access(
    read: &Value,
    fields: &serde_json::Map<String, Value>,
    connection: &Grant,
) -> Option<&'static str> {
    let keeps = project_grants(read).any(|grant| {
        let live = grant["expires_at"]
            .as_str()
            .map_or(grant["expires_at"].is_null(), |at| {
                chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|at| at > chrono::Utc::now())
            });
        live && grant["depth"] == 0
            && grant["subject_type"] == "user"
            && same_person(Some(&grant["subject_id"]), connection)
            && grant["effect"] == "allow"
            && grant["actions"]
                .as_array()
                .is_some_and(|actions| actions.contains(&json!("manage_access")))
    });
    (fields.get("private") == Some(&json!(true)) && !keeps).then_some(
        "Making this private would remove your own access to it. Make that change yourself in Studio.",
    )
}

/// Change parent lists the organization and its business units.
fn project_parents(read: &Value) -> Vec<Value> {
    read["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|resource| {
            matches!(
                resource["kind"].as_str(),
                Some("organization" | "business_unit")
            ) && resource["id"] != read["access"]["resource"]["id"]
                && resource["id"] != read["access"]["resource"]["parentId"]
        })
        .map(|resource| resource["id"].clone())
        .collect()
}

fn project_grants(read: &Value) -> impl Iterator<Item = &Value> {
    read["access"]["grants"].as_array().into_iter().flatten()
}

fn revocable_grants(read: &Value) -> Vec<Value> {
    project_grants(read)
        .filter(|grant| grant["canRevoke"] == true && grant["depth"] == 0)
        .map(|grant| grant["id"].clone())
        .collect()
}

fn has_revocable_grant(read: &Value) -> bool {
    !revocable_grants(read).is_empty()
}

/// The person a grant is given to; a group's grant names nobody.
fn grant_person(read: &Value, fields: &serde_json::Map<String, Value>) -> Option<Value> {
    let grant = fields.get("grant")?;
    project_grants(read)
        .find(|shown| shown["id"] == *grant && shown["subject_type"] == "user")
        .map(|shown| shown["subject_id"].clone())
}

fn always(_: &Value) -> bool {
    true
}

/// No group has the name yet, so sending the same group again adds nothing.
fn new_group_name(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let name = fields.get("name").and_then(Value::as_str).map(str::trim);
    !read["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|group| group["name"].as_str().map(str::trim) == name)
}

/// The parent is one the page shows, and no unit there has the name yet, so sending the
/// same unit again adds nothing.
fn unit_parent_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let parent = fields.get("parentId").unwrap_or(&Value::Null);
    let name = fields.get("name").and_then(Value::as_str).map(str::trim);
    (parent.is_null() || ids_in(read, "units").contains(parent))
        && !read["units"].as_array().into_iter().flatten().any(|unit| {
            unit["parent_id"] == *parent && unit["name"].as_str().map(str::trim) == name
        })
}

/// Add alert, and Pause, Enable or an edit beside each alert, for alerts that notify one of
/// the person's API destinations. An alert that notifies an agent wakes it each time it fires,
/// which is standing work in the person's name, so those stay with the person.
const ALERT_WRITES: &[Write] = &[
    Write {
        name: "add",
        router: crate::alerts::router,
        method: Method::POST,
        path: "/api/v1/alerts",
        send: Send::Form {
            form: r#"{"operationId":"a new UUID for this alert; sending it again is safe","name":"the alert's name","projectId":"an id from projects","destinationId":"an id from destinations","environment":"the environment, such as production","service":"the service name","kind":"log_count or http_status_count","message":"for log_count, the log message to count, else null","statusCode":"for http_status_count, the HTTP status to count, else null","threshold":"the count above which it fires","windowSeconds":"whole minutes in seconds, 60 to 86400","durationSeconds":"how long it stays above, whole minutes in seconds, 0 to 86400","enabled":"true or false"}"#,
            fixed: None,
            fits: alert_fits,
            whole: true,
        },
        offered: alerts_addable,
        extra: Extra::NONE,
    },
    Write {
        name: "edit",
        router: crate::alerts::router,
        method: Method::PUT,
        path: "/api/v1/alerts/{alert}",
        send: Send::Form {
            form: r#"{"alert":"the id of an alert in items that notifies a destination","name":"the alert's name","projectId":"an id from projects","destinationId":"an id from destinations","environment":"the environment","service":"the service name","kind":"log_count or http_status_count","message":"for log_count, the log message to count, else null","statusCode":"for http_status_count, the HTTP status to count, else null","threshold":"the count above which it fires","windowSeconds":"whole minutes in seconds, 60 to 86400","durationSeconds":"whole minutes in seconds, 0 to 86400","enabled":"true or false; false pauses it"}"#,
            fixed: None,
            fits: alert_edit_fits,
            whole: true,
        },
        offered: alerts_editable,
        extra: Extra::NONE,
    },
    Write {
        name: "delete",
        router: crate::alerts::router,
        method: Method::DELETE,
        path: "/api/v1/alerts/{alert}",
        send: Send::Choice {
            form: r#"{"alert":"the id of the alert in items the person confirmed deleting; its notifications stop"}"#,
            name: "alert",
            ids: editable_alerts,
            request: None,
        },
        offered: alerts_listed,
        extra: Extra::NONE,
    },
    Write {
        name: "test-destination",
        router: crate::alerts::router,
        method: Method::POST,
        path: "/api/v1/alert-destinations/{destination}/test",
        send: Send::Choice {
            form: r#"{"destination":"the id of a destination in destinations; it gets a test alert, and a failed delivery answers with why it failed"}"#,
            name: "destination",
            ids: alert_destinations,
            request: None,
        },
        offered: |read| !alert_destinations(read).is_empty(),
        extra: Extra {
            receipt: &["delivered"],
            ..Extra::NONE
        },
    },
];

/// Test shows beside each destination the page lists.
fn alert_destinations(read: &Value) -> Vec<Value> {
    ids_in(read, "destinations")
}

fn any_fields(_: &Value, _: &serde_json::Map<String, Value>) -> bool {
    true
}

fn ids_in(read: &Value, list: &str) -> Vec<Value> {
    read[list]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| item["id"].clone())
        .collect()
}

fn alerts_listed(read: &Value) -> bool {
    !editable_alerts(read).is_empty()
}

/// Alerts the agent can edit or delete: those that notify a destination.
fn editable_alerts(read: &Value) -> Vec<Value> {
    read["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|alert| !alert["destinationId"].is_null())
        .map(|alert| alert["id"].clone())
        .collect()
}

fn alerts_addable(read: &Value) -> bool {
    !ids_in(read, "projects").is_empty() && !ids_in(read, "destinations").is_empty()
}

fn alerts_editable(read: &Value) -> bool {
    alerts_addable(read) && !editable_alerts(read).is_empty()
}

/// The alert's project and destination are ones the page shows.
fn alert_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let shown = |list: &str, field: &str| {
        fields
            .get(field)
            .is_some_and(|id| ids_in(read, list).contains(id))
    };
    shown("projects", "projectId") && shown("destinations", "destinationId")
}

fn alert_edit_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    fields
        .get("alert")
        .is_some_and(|alert| editable_alerts(read).contains(alert))
        && alert_fits(read, fields)
}

/// The instance Models tab's choices, which only an installation administrator can change.
const INSTANCE_MODEL_WRITES: &[Write] = &[
    Write {
        name: "default",
        router: crate::provider_models::router,
        method: Method::POST,
        path: "/api/v1/models/settings",
        send: Send::Form {
            form: r#"{"role":"required: system or discovery for that job's default model, or decisions for the Decisions choice","connectionId":"required: an id from connections (for decisions, from decisions.connections or decisions.platformConnectionId), or null with modelId null to clear the choice","modelId":"required: an exact model id that connection offers, or null with connectionId null"}"#,
            fixed: Some(r#"{"scope":"instance"}"#),
            fits: any_fields,
            whole: true,
        },
        offered: manages_instance_models,
        extra: Extra::NONE,
    },
    Write {
        name: "reasoning",
        router: crate::provider_models::router,
        method: Method::POST,
        path: "/api/v1/models/reasoning",
        send: Send::Form {
            form: r#"{"effort":"required: a level from reasoningOptions.instance.supported, or null for the model's own default"}"#,
            fixed: Some(r#"{"scope":"instance","role":"discovery"}"#),
            fits: any_fields,
            whole: true,
        },
        offered: instance_reasoning_adjustable,
        extra: Extra::NONE,
    },
];

/// The personal Models tab's choices, which are the person's own.
const PERSONAL_MODEL_WRITES: &[Write] = &[
    Write {
        name: "default",
        router: crate::provider_models::router,
        method: Method::POST,
        path: "/api/v1/models/settings",
        send: Send::Form {
            form: r#"{"role":"required: system or discovery","connectionId":"required: an id from connections, or null with modelId null to inherit the instance's choice","modelId":"required: an exact model id that connection offers, or null with connectionId null"}"#,
            fixed: Some(r#"{"scope":"personal"}"#),
            fits: any_fields,
            whole: true,
        },
        offered: |_| true,
        extra: Extra::NONE,
    },
    Write {
        name: "reasoning",
        router: crate::provider_models::router,
        method: Method::POST,
        path: "/api/v1/models/reasoning",
        send: Send::Form {
            form: r#"{"effort":"required: a level from reasoningOptions.personal.supported, or null for the model's own default"}"#,
            fixed: Some(r#"{"scope":"personal","role":"discovery"}"#),
            fits: any_fields,
            whole: true,
        },
        offered: personal_reasoning_adjustable,
        extra: Extra::NONE,
    },
    Write {
        name: "coding-agent",
        router: crate::provider_models::router,
        method: Method::POST,
        path: "/api/v1/models/coding-agent",
        send: Send::Form {
            form: r#"{"codingAgent":"required: Automatic as null, an id from connectedCodingAgents, or the saved codingAgent"}"#,
            fixed: None,
            fits: coding_agent_offered,
            whole: true,
        },
        offered: |_| true,
        extra: Extra::NONE,
    },
];

/// The Coding agent picker lists Automatic, the agents the person connected, and the saved
/// choice after its subscription was disconnected.
fn coding_agent_offered(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    match fields.get("codingAgent") {
        Some(Value::Null) => true,
        Some(agent) => {
            *agent == read["codingAgent"]
                || read["connectedCodingAgents"]
                    .as_array()
                    .is_some_and(|connected| connected.contains(agent))
        }
        None => false,
    }
}

fn manages_instance_models(read: &Value) -> bool {
    read["canManageInstance"] == true
}

fn instance_reasoning_adjustable(read: &Value) -> bool {
    manages_instance_models(read) && reasoning_picker(&read["reasoningOptions"]["instance"])
}

fn personal_reasoning_adjustable(read: &Value) -> bool {
    reasoning_picker(&read["reasoningOptions"]["personal"])
}

/// The reasoning picker shows once the Discovery model advertises levels.
fn reasoning_picker(options: &Value) -> bool {
    options["adjustable"] == true
        && options["supported"]
            .as_array()
            .is_some_and(|levels| !levels.is_empty())
}

/// Use provider shows beside each active connection the person manages that isn't in use.
fn inference_selectable(read: &Value) -> Vec<Value> {
    inference_connection_ids(read, |connection| {
        connection["state"] == "active" && connection["selected"] == false
    })
}

/// Disconnect, or Retry disconnect, shows beside each connection the person manages.
fn inference_revocable(read: &Value) -> Vec<Value> {
    inference_connection_ids(read, |_| true)
}

fn inference_connection_ids(read: &Value, shown: fn(&Value) -> bool) -> Vec<Value> {
    read["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|connection| connection["canManage"] == true && shown(connection))
        .map(|connection| connection["id"].clone())
        .collect()
}

fn inference_select_offered(read: &Value) -> bool {
    !inference_selectable(read).is_empty()
}

fn inference_revoke_offered(read: &Value) -> bool {
    !inference_revocable(read).is_empty()
}

/// The thread list section shows once the organization's Slack app is installed.
fn thread_list_shown(read: &Value) -> bool {
    read["threadList"].is_object()
}

/// The alignment channel section shows once the organization's Slack app is installed.
fn alignment_channel_shown(read: &Value) -> bool {
    read["alignmentChannel"].is_object()
}

/// The external sharing switch is enabled for someone who may manage it.
fn external_sharing_managed(read: &Value) -> bool {
    read["externalSharing"]["canManage"] == true
}

/// Disconnect shows beside the installed Slack app, which names its workspace.
fn slack_installed(read: &Value) -> bool {
    read["install"].is_object()
}

fn slack_workspace(read: &Value) -> Value {
    json!({
        "workspaceId": read["install"]["workspaceId"],
        "workspaceName": read["install"]["workspaceName"],
    })
}

/// Cancel shows while a Slack app Hamster made waits to be allowed.
fn slack_app_waiting(read: &Value) -> bool {
    read["pending"].is_object()
}

fn slack_waiting_app(read: &Value) -> Value {
    json!({ "appId": read["pending"]["appId"] })
}

/// Removing the Slack app ends every connection made through it, so a connection Slack works
/// through would end itself.
fn through_slack(
    _: &Value,
    _: &serde_json::Map<String, Value>,
    grant: &Grant,
) -> Option<&'static str> {
    (grant.client_id == "slack").then_some(THROUGH_SLACK)
}

const THROUGH_SLACK: &str = "You're working through Slack, and removing the Slack app would end this connection. Make that change yourself in Studio.";

/// The Previews part shows only while the installation offers previews, and the size pickers
/// only while it offers more than one size, so the save sets those fields only then.
fn delivery_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    (!fields.contains_key("previewLinks") || read["previewLinks"]["offered"] == true)
        && (!(fields.contains_key("size") || fields.contains_key("largestSize"))
            || read["chooseSize"] == true)
}

/// The project's build providers can be changed while it has one chosen (Remove and the
/// priority arrows) or one active to add; the page's read already needs an organization admin.
fn build_shown(read: &Value) -> bool {
    let has = |list: &str, found: fn(&Value) -> bool| {
        read[list]
            .as_array()
            .is_some_and(|items| items.iter().any(found))
    };
    has("connectionIds", |_| true)
        || has("connections", |connection| connection["state"] == "active")
}

/// The knowledge dreaming switch is enabled for someone who may change it.
fn knowledge_changeable(read: &Value) -> bool {
    read["canChange"] == true
}

/// The budget change sends the switch as the page shows it, so it can't turn dreaming off.
fn knowledge_switch_kept(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    fields.get("enabled") == Some(&read["enabled"])
}

/// Comparisons per review shows while dreaming is on.
fn knowledge_comparisons(read: &Value) -> bool {
    knowledge_changeable(read) && read["enabled"] == true
}

/// Run a review now: dreaming is on, no review is queued or running, and the last one's
/// cooldown has passed.
fn knowledge_run(read: &Value) -> bool {
    let cooling = read["cooldownUntil"]
        .as_str()
        .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok())
        .is_some_and(|until| until > chrono::Utc::now());
    knowledge_comparisons(read) && read["activeRun"].is_null() && !cooling
}

/// A review request carries the last review the page shows, so a retry after that review
/// finished no longer matches and starts nothing.
fn knowledge_last_review(read: &Value) -> Value {
    json!({ "lastReview": read["lastReview"] })
}

/// Rebuild caches: the person may approve, the service answers, and a cache failed.
fn dependencies_retry(read: &Value) -> bool {
    let failed = |preparation: &Value| {
        let status = &preparation["status"];
        let outcome = &status["result"]["outcome"]["status"];
        let outcome = if outcome.is_null() {
            &status["build"]["state"]
        } else {
            outcome
        };
        outcome == "failed"
    };
    read["permissions"]["retry"] == true
        && read["available"] == true
        && read["preparations"]
            .as_array()
            .is_some_and(|all| all.iter().any(failed))
}

/// The actions a custom role can hold, as the role editor offers them: admin rights come only
/// from the Admin default role.
fn custom_role_actions(read: &mut Value) {
    if let Some(actions) = read["actions"].as_array_mut() {
        actions.retain(|action| {
            !crate::authz::ADMIN_ONLY_ACTIONS.contains(&action.as_str().unwrap_or_default())
        });
    }
}

/// Build's Network picker offers only connected networks, by name.
fn build_network_choices(read: &mut Value) {
    if let Some(networks) = read["networks"]["connections"].as_array_mut() {
        networks.retain(|network| network["state"] == "active");
        for network in networks {
            *network = json!({"id": network["id"], "name": network["name"]});
        }
    }
}

/// Instance Inference lists the instance's inference connections. The page also lists the
/// person's older organization connections from every organization they belong to, which a
/// connection bound to one organization does not see.
fn instance_inference_connections(read: &mut Value) {
    inference_connections(read, "instance");
}

/// Personal Inference lists the person's own inference connections.
fn personal_inference_connections(read: &mut Value) {
    inference_connections(read, "personal");
}

/// The instance Models tab shows the instance's providers, defaults and reasoning, and the
/// Decisions choice; the person's own choices and coding agent are the Personal tab's.
fn instance_inference_models(read: &mut Value) {
    for list in ["connections", "unusable", "defaults", "reasoning"] {
        keep_scope(&mut read[list], "instance");
    }
    if let Some(settings) = read.as_object_mut() {
        settings.remove("codingAgent");
    }
    keep_scope_key(&mut read["reasoningOptions"], "instance");
}

/// The personal Models tab shows the person's choices over the instance's providers and
/// defaults, which they inherit, and their coding agent. The Decisions choice and the instance's
/// reasoning are the instance tab's.
fn personal_inference_models(read: &mut Value) {
    if let Some(settings) = read.as_object_mut() {
        settings.remove("decisions");
    }
    if let Some(defaults) = read["defaults"].as_array_mut() {
        defaults.retain(|default| default["role"] != "decisions");
    }
    keep_scope(&mut read["reasoning"], "personal");
    keep_scope_key(&mut read["reasoningOptions"], "personal");
    let providers = read
        .as_object_mut()
        .and_then(|settings| settings.remove("providers"))
        .unwrap_or_default();
    let connected: Vec<&str> = crate::providers::SUBSCRIPTIONS
        .into_iter()
        .filter(|(_, library, _)| {
            providers["connections"]
                .as_array()
                .is_some_and(|connections| {
                    connections.iter().any(|connection| {
                        connection["libraryId"] == *library && connection["state"] == "active"
                    })
                })
        })
        .map(|(agent, ..)| agent)
        .collect();
    read["connectedCodingAgents"] = json!(connected);
}

fn keep_scope(items: &mut Value, scope: &str) {
    if let Some(items) = items.as_array_mut() {
        items.retain(|item| item["scope"] == scope);
    }
}

fn keep_scope_key(options: &mut Value, scope: &str) {
    if let Some(options) = options.as_object_mut() {
        options.retain(|key, _| key == scope);
    }
}

fn inference_connections(read: &mut Value, scope: &str) {
    if let Some(connections) = read["connections"].as_array_mut() {
        connections.retain(|connection| {
            connection["scope"] == scope
                && connection["capability"]
                    .as_str()
                    .is_none_or(|capability| capability == "inference")
        });
    }
}

/// Personal Source lists the person's Git connections that aren't revoked.
fn live_git_connections(read: &mut Value) {
    if let Some(connections) = read["gitConnections"]["connections"].as_array_mut() {
        connections.retain(|connection| connection["status"] != "revoked");
    }
}

/// Rename, a notification level and Revoke beside each of the person's agents in the
/// connection's organization, Remove beside each webhook, and the person's Slack direct messages
/// level. Each change to an agent or webhook can cut off projects this connection doesn't cover,
/// so only a connection covering every project makes it. Only Revoke refuses the connection in
/// use: its own name, level and webhook are the agent's to change through its own tools too.
/// Adding an agent, its projects, a new token, a webhook's address and its test stay with the
/// person.
const AGENT_CONNECTION_WRITES: &[Write] = &[
    Write {
        name: "rename",
        router: crate::agent_access::router,
        method: Method::PATCH,
        path: "/api/v1/agent-connections/{connection}",
        send: Send::Form {
            form: r#"{"connection":"the id of a connection in connections","label":"its new name"}"#,
            fixed: None,
            fits: |read, fields| {
                fields
                    .get("connection")
                    .is_some_and(|connection| agent_connections(read).contains(connection))
            },
            whole: true,
        },
        offered: |read| !agent_connections(read).is_empty(),
        extra: Extra {
            whole_organization: true,
            ..Extra::NONE
        },
    },
    Write {
        name: "notifications",
        router: crate::system_mcp::events::updates::router,
        method: Method::PUT,
        path: "/api/v1/organizations/{org}/updates/profiles",
        send: Send::Form {
            form: r#"{"target":"the id of a connection in connections, or the connectionId of a standalone webhook in updates.destinations","profile":"all, balanced or none, as levels describes them"}"#,
            fixed: None,
            fits: |read, fields| {
                fields
                    .get("target")
                    .is_some_and(|target| notification_targets(read).contains(target))
            },
            whole: true,
        },
        offered: |read| !notification_targets(read).is_empty(),
        extra: Extra {
            whole_organization: true,
            ..Extra::NONE
        },
    },
    Write {
        name: "revoke",
        router: crate::agent_access::router,
        method: Method::DELETE,
        path: "/api/v1/agent-connections/{connection}",
        send: Send::Choice {
            form: r#"{"connection":"the id of a connection in connections the person confirmed revoking; its agent stops working at once and this can't be undone"}"#,
            name: "connection",
            ids: agent_connections,
            request: None,
        },
        offered: |read| !agent_connections(read).is_empty(),
        extra: Extra {
            own: Some(|_, fields, grant| {
                same_id(fields.get("connection"), grant.id).then_some(OWN_CONNECTION)
            }),
            whole_organization: true,
            ..Extra::NONE
        },
    },
    Write {
        name: "webhook-remove",
        router: crate::system_mcp::events::settings::router,
        method: Method::DELETE,
        path: "/api/v1/agent-connections/{connection}/webhook",
        send: Send::Choice {
            form: r#"{"connection":"the connectionId of a webhook in updates.destinations the person confirmed removing; its updates stop"}"#,
            name: "connection",
            ids: webhooks,
            request: None,
        },
        offered: |read| !webhooks(read).is_empty(),
        extra: Extra {
            whole_organization: true,
            ..Extra::NONE
        },
    },
    Write {
        name: "slack-direct-messages",
        router: crate::chat::mine::router,
        method: Method::PUT,
        path: "/api/v1/organizations/{org}/chat/slack/direct-messages",
        send: Send::Form {
            form: r#"{"profile":"all, balanced or none (Home only), as levels describes them"}"#,
            fixed: None,
            fits: any_fields,
            whole: true,
        },
        offered: |read| read["slackDirectMessages"]["linked"] == true,
        extra: Extra::NONE,
    },
];

/// The person's live agents in the connection's organization, as the page lists them.
fn agent_connections(read: &Value) -> Vec<Value> {
    read["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|connection| connection["status"] != "revoked")
        .map(|connection| connection["id"].clone())
        .collect()
}

/// Each agent and each standalone webhook has its own notification level on the page.
fn notification_targets(read: &Value) -> Vec<Value> {
    let mut targets = agent_connections(read);
    targets.extend(
        read["updates"]["destinations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|destination| destination["standalone"] == true)
            .map(|destination| destination["connectionId"].clone()),
    );
    targets
}

const OWN_CONNECTION: &str =
    "This is the connection you're using. Make that change yourself in Studio.";

/// Webhooks the Webhooks & notifications card lists, each with Remove.
fn webhooks(read: &Value) -> Vec<Value> {
    read["updates"]["destinations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|destination| destination["kind"] == "webhook")
        .map(|destination| destination["connectionId"].clone())
        .filter(|id| !id.is_null())
        .collect()
}

/// Agents lists the person's connections in the connection's organization, each with only the
/// projects this connection covers. Revoked ones stay out, as before.
fn covered_agent_connections(
    read: &mut Value,
    organization: Uuid,
    covered: &BTreeSet<Uuid>,
    whole: bool,
) {
    let covers = |project: &Value| {
        project
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_some_and(|id| covered.contains(&id))
    };
    if let Some(connections) = read["connections"].as_array_mut() {
        connections.retain(|connection| {
            connection["orgId"] == json!(organization) && connection["status"] != "revoked"
        });
        for connection in connections {
            if !covers(&connection["projectId"]) {
                connection["projectId"] = Value::Null;
                connection["projectName"] = Value::Null;
            }
            if let Some(also) = connection["alsoProjects"].as_array_mut() {
                also.retain(|project| covers(&project["id"]));
            }
        }
    }
    if let Some(organizations) = read["browserOnlyOrgIds"].as_array_mut() {
        organizations.retain(|id| *id == json!(organization));
    }
    // A destination shows with its connection; a standalone webhook has no connection in the
    // list and can reach any project, so only a connection covering every project sees it.
    let kept = agent_connections(read);
    let on_covered: Vec<_> = read["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|connection| {
            !connection["projectId"].is_null()
                || connection["alsoProjects"]
                    .as_array()
                    .is_some_and(|projects| !projects.is_empty())
        })
        .map(|connection| connection["id"].clone())
        .collect();
    let updates = &mut read["updates"];
    if let Some(destinations) = updates["destinations"].as_array_mut() {
        let before = destinations.len();
        destinations.retain(|destination| match &destination["connectionId"] {
            Value::Null => true,
            id if whole => kept.contains(id) || destination["standalone"] == true,
            id => on_covered.contains(id),
        });
        // The summary then speaks only for the receivers left.
        if destinations.len() != before {
            let set_up = !destinations.is_empty();
            let last = destinations
                .iter()
                .filter_map(|destination| destination["lastDeliveryAt"].as_str())
                .max_by_key(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .map(str::to_owned);
            updates["setUp"] = json!(set_up);
            updates["lastDeliveredAt"] = json!(last);
        }
    }
}

/// Alerts lists the person's alerts, the projects they can alert on and their agents' webhooks
/// in every organization; an agent sees only its connection's organization and covered projects.
fn covered_alerts(read: &mut Value, organization: Uuid, covered: &BTreeSet<Uuid>, _: bool) {
    let covers = |project: &Value| {
        project
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_some_and(|id| covered.contains(&id))
    };
    if let Some(items) = read["items"].as_array_mut() {
        items.retain(|alert| covers(&alert["projectId"]));
    }
    if let Some(projects) = read["projects"].as_array_mut() {
        projects
            .retain(|project| project["orgId"] == json!(organization) && covers(&project["id"]));
    }
    if let Some(agents) = read["agents"].as_array_mut() {
        for agent in agents.iter_mut() {
            if let Some(projects) = agent["projectIds"].as_array_mut() {
                projects.retain(|project| covers(project));
            }
        }
        agents.retain(|agent| {
            agent["projectIds"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty())
        });
    }
    // The page's list is capped and leaves out alerts the person can no longer read, so it can't
    // tell an unused destination from one only hidden alerts use: only covered alerts' show.
    let kept: Vec<_> = read["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|alert| alert["destinationId"].clone())
        .filter(|id| !id.is_null())
        .collect();
    if let Some(destinations) = read["destinations"].as_array_mut() {
        destinations.retain(|destination| kept.contains(&destination["id"]));
    }
}

/// While the service doesn't answer, the page lists no caches. Beside each cache it shows its
/// state and outcome; the saved build record also lists every source file.
fn dependencies_shown(read: &mut Value) {
    if read["available"] != true {
        read["preparations"] = json!([]);
    }
    for cache in read["preparations"].as_array_mut().into_iter().flatten() {
        if let Some(status) = cache["status"].as_object_mut() {
            status.retain(|name, _| matches!(name.as_str(), "build" | "result"));
            only(status.get_mut("build"), &["state"]);
            only(status.get_mut("result"), &["outcome"]);
        }
        only(
            cache.pointer_mut("/status/result/outcome"),
            &["status", "reason", "code"],
        );
    }
}

fn only(part: Option<&mut Value>, fields: &[&str]) {
    if let Some(part) = part.and_then(Value::as_object_mut) {
        part.retain(|name, _| fields.contains(&name.as_str()));
    }
}

/// Who is told about an incident shows once an application in production can open one.
fn production_application(read: &Value) -> bool {
    read["credentials"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|application| {
            application["revoked_at"].is_null()
                && application["environment"].as_str().is_some_and(|name| {
                    matches!(name.trim().to_lowercase().as_str(), "production" | "prod")
                })
        })
}

/// Save shows to a manager while Slack is connected.
fn incident_destinations_offered(read: &Value) -> bool {
    let told = &read["incidentDestinations"];
    told["canManage"] == true && told["slackConnected"] == true
}

/// The channel is none, one the page lists, or the one already chosen.
fn incident_channel_fits(read: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    let told = &read["incidentDestinations"];
    let channel = fields.get("channel").unwrap_or(&Value::Null);
    channel.is_null()
        || told["channel"]["id"] == *channel
        || ids_in(told, "channels").contains(channel)
}

/// Text an outsider wrote can reach an agent, so an agent can't silence every incident.
fn nobody_told(
    _: &Value,
    fields: &serde_json::Map<String, Value>,
    _: &Grant,
) -> Option<&'static str> {
    (fields["notifyAdmins"] != true && fields["notifyAdders"] != true && fields["channel"].is_null())
        .then_some("This would leave nobody told when a production incident opens, so the person makes that change on the Telemetry page, at the url its read gives.")
}

/// Repositories whose export `shown` picks, while the page lists exports: the project's source
/// is Our Git, exports are available, and the project selected the repository.
fn exports(read: &Value, shown: fn(&Value) -> bool) -> Vec<Value> {
    if read["provider"] != "our_git" || read["exportAvailable"] != true {
        return Vec::new();
    }
    let selected: Vec<&Value> = read["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|repository| &repository["repositoryId"])
        .collect();
    read["exports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|export| selected.contains(&&export["repositoryId"]) && shown(export))
        .map(|export| export["repositoryId"].clone())
        .collect()
}

/// Disconnect shows beside each connected export.
fn connected_exports(read: &Value) -> Vec<Value> {
    exports(read, |_| true)
}

/// Saving the mode an export already has is disabled on the page.
fn two_way_exports(read: &Value) -> Vec<Value> {
    exports(read, |export| export["syncMode"] == "two_way")
}

/// Import commits shows beside an export the other host moved ahead of, unless a conflict has
/// to be resolved first or the two share no history. After the other host's branch was
/// rewritten it also brings back commits removed there, so that one stays with the person.
fn importable_exports(read: &Value) -> Vec<Value> {
    exports(read, |export| {
        export["state"] == "diverged"
            && !["conflict", "unrelated", "remote_rewritten"]
                .contains(&export["reason"].as_str().unwrap_or_default())
    })
}

/// How search learns that the person can open a page without changing anything.
enum Who {
    /// The read route has no side effects, so its own answer decides.
    Route,
    /// The page belongs to the installation's administrators, as its handler checks.
    InstallationAdministrator,
    /// Every signed-in person opens the page, so search runs none of its reads: they write,
    /// reach outside Studio or cost more than a search should.
    Anyone,
    /// The read route reaches outside Studio, so the same action its handler checks on the
    /// organization decides.
    OrganizationAction(&'static str),
    /// The project page shows for this action on the project, as the Settings nav decides,
    /// and its reads write, reach outside Studio, or check less than the page does.
    ProjectAction(&'static str),
}

enum Reach {
    /// The page shows the connection's organization or project, or, for an instance or personal
    /// page, whatever the person's own role shows.
    Grant,
    /// The page lists the person's things in every organization they belong to, so the answer
    /// keeps only the connection's organization and the projects it covers. This narrows reads
    /// only: a write on such a page checks the connection's coverage of what it changes itself.
    /// Rows with this reach name their fields, so a new field stays out until it is narrowed.
    /// The last argument says whether the connection covers every project in the organization.
    Covered(fn(&mut Value, Uuid, &BTreeSet<Uuid>, bool)),
    /// The page shows every project in the organization, so only a connection covering all
    /// of them may see it.
    WholeOrganization,
    /// The page's reads need the person's own browser session, so it stays with them.
    Person,
}

enum Link {
    Page(SettingsPage),
    /// One tab of a page, as `?tab=` opens it.
    Tab(SettingsPage, &'static str),
    Project(ProjectSettingsPage),
}

pub(super) const PAGES: &[Page] = &[
    Page {
        key: "people",
        scope: Scope::Organization,
        label: "People",
        search_words: &[
            "people",
            "members",
            "member",
            "invitations",
            "invite",
            "pending invitations",
            "suspended",
            "recovery accounts",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::authz::router,
        read: OVERVIEW,
        fields: &["members", "memberCount", "tiers", "projects"],
        also: &[Also {
            name: "identity",
            loads: Loads::WithPage,
            router: crate::auth::identity_admin::router,
            read: IDENTITY,
            fields: &[
                "users",
                "invitations",
                "invitationPolicyError",
                "capabilities",
                "mode",
            ],
        }],
        writes: PEOPLE_WRITES,
        withhold: &["/identity/users/*/issuer", "/identity/users/*/subject"],
        hidden: Some(project_names),
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationPeople),
    },
    Page {
        key: "sign-in",
        scope: Scope::Organization,
        label: "Sign-in",
        search_words: &[
            "sign-in",
            "sign in",
            "login",
            "single sign-on",
            "sso",
            "identity providers",
            "identity provider",
            "issuer",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::auth::identity_admin::router,
        read: IDENTITY,
        fields: &["issuer", "providers", "capabilities"],
        also: &[],
        writes: &[],
        withhold: &[
            "/capabilities/inviteMembers",
            "/capabilities/inviteNewIdentity",
            "/capabilities/emailInvitations",
        ],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::OrganizationSignIn),
    },
    Page {
        key: "units",
        scope: Scope::Organization,
        label: "Business units",
        search_words: &[
            "business units",
            "units",
            "departments",
            "teams",
            "organization structure",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::authz::router,
        read: OVERVIEW,
        fields: &["units"],
        also: &[],
        writes: UNIT_WRITES,
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::OrganizationUnits),
    },
    Page {
        key: "projects",
        scope: Scope::Organization,
        label: "Projects",
        search_words: &[
            "archived projects",
            "projects",
            "project list",
            "project repositories",
            "repository connections",
            "connect repository",
            "rename project",
            "project name",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::authz::router,
        read: OVERVIEW,
        fields: &[
            "projects",
            "units",
            "repositories",
            "repositoriesUnavailable",
        ],
        also: &[],
        writes: PROJECT_WRITES,
        withhold: &[],
        hidden: None,
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationProjects),
    },
    Page {
        key: "groups",
        scope: Scope::Organization,
        label: "Groups",
        search_words: &[
            "group",
            "groups",
            "group members",
            "teams of people",
            "user groups",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::authz::router,
        read: OVERVIEW,
        fields: &["groups"],
        also: &[],
        writes: GROUP_WRITES,
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::OrganizationGroups),
    },
    Page {
        key: "roles",
        scope: Scope::Organization,
        label: "Roles",
        search_words: &[
            "role",
            "roles",
            "custom roles",
            "default roles",
            "permissions",
            "actions",
            "role tiers",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::authz::router,
        read: OVERVIEW,
        fields: &["tiers", "roles", "actions"],
        also: &[],
        writes: ROLE_WRITES,
        withhold: &[],
        hidden: Some(custom_role_actions),
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::OrganizationRoles),
    },
    Page {
        key: "activity",
        scope: Scope::Organization,
        label: "Activity",
        search_words: &[
            "activity",
            "audit",
            "audit log",
            "history",
            "recent changes",
            "events",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::authz::router,
        read: OVERVIEW,
        fields: &["audit"],
        also: &[],
        writes: &[],
        withhold: &[],
        hidden: None,
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationActivity),
    },
    Page {
        key: "agents",
        scope: Scope::Organization,
        label: "Agents",
        search_words: &[
            "agents",
            "slack",
            "slack app",
            "chat",
            "thread list",
            "thread list channel",
            "alignment channel",
            "external sharing",
            "prototype sharing",
            "share links",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::chat::setup::router,
        read: "/api/v1/admin/organizations/{org}/chat/slack",
        fields: &["available", "requestUrl", "setup", "install", "pending"],
        also: &[
            Also {
                name: "threadList",
                loads: Loads::WithPage,
                router: crate::chat::thread_list::router,
                read: "/api/v1/admin/organizations/{org}/chat/slack/thread-list",
                fields: &[],
            },
            Also {
                name: "alignmentChannel",
                loads: Loads::WithPage,
                router: crate::chat::alignment::router,
                read: "/api/v1/admin/organizations/{org}/chat/slack/alignment-channel",
                fields: &[],
            },
            Also {
                name: "externalSharing",
                loads: Loads::WithPage,
                router: crate::media::router,
                read: "/api/v1/admin/organizations/{org}/media/external-sharing",
                fields: &["enabled", "canManage"],
            },
        ],
        writes: &[
            Write {
                name: "thread-list",
                router: crate::chat::thread_list::router,
                method: Method::PUT,
                path: "/api/v1/admin/organizations/{org}/chat/slack/thread-list",
                send: Send::Form {
                    form: r#"{"channel":"required: a channel id from threadList.options, or null to clear the organization's default channel (project channels stay)","projectChannels":"optional array. Leave it out to keep each project's channel; when sent it replaces them all, and [] clears them. Each entry is {\"projectId\": a project id, \"mode\": \"default\", \"channel\" or \"off\", \"channel\": a channel id for channel mode, else null}"}"#,
                    fixed: None,
                    fits: any_fields,
                    whole: false,
                },
                offered: thread_list_shown,
                extra: Extra::NONE,
            },
            Write {
                name: "alignment-channel",
                router: crate::chat::alignment::router,
                method: Method::PUT,
                path: "/api/v1/admin/organizations/{org}/chat/slack/alignment-channel",
                send: Send::Form {
                    form: r#"{"channel":"required: a channel id from alignmentChannel.options, or null to clear the organization's default channel (project channels stay)","projectChannels":"optional array. Leave it out to keep each project's channel; when sent it replaces them all, and [] clears them. Each entry is {\"projectId\": a project id, \"mode\": \"default\", \"channel\" or \"off\", \"channel\": a channel id for channel mode, else null}"}"#,
                    fixed: None,
                    fits: any_fields,
                    whole: false,
                },
                offered: alignment_channel_shown,
                extra: Extra::NONE,
            },
            Write {
                name: "external-sharing",
                router: crate::media::router,
                method: Method::PUT,
                path: "/api/v1/admin/organizations/{org}/media/external-sharing",
                send: Send::Form {
                    form: r#"{"enabled":"required: true or false"}"#,
                    fixed: None,
                    fits: any_fields,
                    whole: false,
                },
                offered: external_sharing_managed,
                extra: Extra::NONE,
            },
            Write {
                name: "disconnect",
                router: crate::chat::setup::router,
                method: Method::DELETE,
                path: "/api/v1/admin/organizations/{org}/chat/slack",
                send: Send::Shown {
                    request: "{}",
                    shown: slack_workspace,
                },
                offered: slack_installed,
                extra: Extra {
                    own: Some(through_slack),
                    ..Extra::NONE
                },
            },
            Write {
                name: "cancel-waiting-app",
                router: crate::chat::app::router,
                method: Method::DELETE,
                path: "/api/v1/admin/organizations/{org}/chat/slack/app",
                send: Send::Shown {
                    request: "{}",
                    shown: slack_waiting_app,
                },
                offered: slack_app_waiting,
                extra: Extra::NONE,
            },
        ],
        withhold: &[],
        hidden: None,
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationAgents),
    },
    Page {
        key: "usage",
        scope: Scope::Organization,
        label: "Usage",
        search_words: &[
            "tokens", "invoice", "usage", "cost", "costs", "bill", "billing", "spend", "spending",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::team_work::usage::router,
        read: "/api/v1/admin/organizations/{org}/usage",
        fields: &[],
        also: &[],
        writes: &[],
        withhold: &[],
        hidden: None,
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationUsage),
    },
    Page {
        key: "source",
        scope: Scope::Organization,
        label: "Organization source",
        search_words: &[
            "source",
            "github",
            "github accounts",
            "installations",
            "repositories",
            "repos",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::github::router,
        read: "/api/v1/admin/organizations/{org}/github",
        fields: &[],
        also: &[],
        // A connection that reaches the page reaches every project the account's
        // repositories link to, so it may disconnect the account.
        writes: &[Write {
            name: "disconnect",
            router: crate::github::router,
            method: Method::DELETE,
            path: "/api/v1/admin/organizations/{org}/github/installations/{installation}",
            send: Send::Choice {
                form: r#"{"installation":"required: the id of one account in installations, as the person confirmed it. Disconnecting it removes its repositories from every project that uses them"}"#,
                name: "installation",
                ids: github_accounts,
                request: None,
            },
            offered: github_accounts_shown,
            extra: Extra::NONE,
        }],
        withhold: &["/githubWaitingAuthorizations"],
        hidden: None,
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationSource),
    },
    Page {
        key: "delivery/dependencies",
        scope: Scope::Project,
        label: "Delivery dependencies",
        search_words: &[
            "dependencies",
            "dependency cache",
            "dependency caches",
            "cache",
            "caches",
            "preparations",
            "preparation",
            "packages",
            "rebuild caches",
            "cache status",
        ],
        who: Who::Route,
        router: crate::dependency_preparations::router,
        read: "/api/v1/organizations/{org}/projects/{project}/dependency-preparations",
        fields: &[],
        also: &[],
        writes: &[Write {
            name: "retry",
            router: crate::dependency_preparations::router,
            method: Method::POST,
            path: "/api/v1/organizations/{org}/projects/{project}/dependency-preparations/retry",
            send: Send::Fixed(None),
            offered: dependencies_retry,
            extra: Extra::NONE,
        }],
        withhold: &[],
        hidden: Some(dependencies_shown),
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Dependencies),
    },
    Page {
        key: "delivery/general",
        scope: Scope::Project,
        label: "Delivery",
        search_words: &[
            "sandbox",
            "sandboxes",
            "previews",
            "memory",
            "delivery",
            "delivery sandbox",
            "sandbox size",
            "docker",
            "preview links",
            "largest size",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::delivery_settings::router,
        read: "/api/v1/admin/organizations/{org}/projects/{project}/delivery-settings",
        fields: &[],
        also: &[],
        writes: &[Write {
            name: "save",
            router: crate::delivery_settings::router,
            method: Method::PUT,
            path: "/api/v1/admin/organizations/{org}/projects/{project}/delivery-settings",
            send: Send::Form {
                form: r#"{"docker":"optional: automatic, always or off (dockerModes)","size":"optional: a value from sizes, when chooseSize","largestSize":"optional: a value from sizes, not smaller than size","previewLinks":"optional: true or false, when previewLinks.offered. Send at least one; the others keep their value"}"#,
                fixed: None,
                fits: delivery_fits,
                whole: false,
            },
            // The page's read already needs an organization admin.
            offered: always,
            extra: Extra::NONE,
        }],
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Delivery),
    },
    Page {
        key: "build",
        scope: Scope::Project,
        label: "Project build",
        search_words: &["build", "build provider", "build connection", "dagger"],
        who: Who::OrganizationAction("manage_org"),
        router: crate::providers::infrastructure::router,
        read: "/api/v1/organizations/{org}/projects/{project}/build-connection",
        fields: &[],
        also: &[],
        writes: &[Write {
            name: "providers",
            router: crate::providers::infrastructure::router,
            method: Method::PUT,
            path: "/api/v1/organizations/{org}/projects/{project}/build-connection",
            send: Send::Form {
                form: r#"{"connectionIds":"required: the project's whole ordered list, highest priority first: ids already in it, or ids from connections whose state is active. One left out is removed; [] uses the installation default"}"#,
                fixed: None,
                fits: any_fields,
                whole: false,
            },
            offered: build_shown,
            extra: Extra::NONE,
        }],
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Build),
    },
    Page {
        key: "source",
        scope: Scope::Project,
        label: "Project source",
        search_words: &[
            "source",
            "repository",
            "repositories",
            "github",
            "our git",
            "base branch",
            "export",
        ],
        who: Who::ProjectAction("git_merge"),
        router: crate::source::router,
        read: "/api/v1/admin/organizations/{org}/projects/{project}/source",
        fields: &[],
        also: &[Also {
            name: "github",
            loads: Loads::WithPage,
            router: crate::github::router,
            read: "/api/v1/admin/organizations/{org}/projects/{project}/github",
            fields: &[],
        }],
        // GitHub repositories are chosen through `update source/repositories`. Connecting or
        // replacing an export carries the other host's token, force sync overwrites commits on
        // another host, and two-way sync brings in commits nobody reviewed here, so those stay
        // with the person.
        writes: &[
            Write {
                name: "our-git",
                router: crate::source::router,
                method: Method::PUT,
                path: "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/selection",
                send: Send::Form {
                    form: r#"{"repositoryId":"add one: an id from ourGitRepositories","repositoryIds":"or replace the whole selection: ids from ourGitRepositories; one left out is no longer selected. Send one of the two"}"#,
                    fixed: None,
                    fits: any_fields,
                    whole: false,
                },
                offered: our_git_selectable,
                extra: Extra::NONE,
            },
            Write {
                name: "export-mode",
                router: crate::source::router,
                method: Method::PATCH,
                path: "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export",
                send: Send::Choice {
                    form: r#"{"repository":"the repositoryId of a two_way export in exports; this makes it mirror_only, so commits merged on the other host no longer come in by themselves"}"#,
                    name: "repository",
                    ids: two_way_exports,
                    request: Some(r#"{"syncMode":"mirror_only"}"#),
                },
                offered: |read| !two_way_exports(read).is_empty(),
                extra: Extra::NONE,
            },
            Write {
                name: "export-remove",
                router: crate::source::router,
                method: Method::DELETE,
                path: "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export",
                send: Send::Choice {
                    form: r#"{"repository":"the repositoryId of the export in exports the person confirmed disconnecting; pushes to that host stop, the repository there stays as it is, and connecting it again needs its access token"}"#,
                    name: "repository",
                    ids: connected_exports,
                    request: None,
                },
                offered: |read| !connected_exports(read).is_empty(),
                extra: Extra::NONE,
            },
            Write {
                name: "export-import",
                router: crate::source::router,
                method: Method::POST,
                path: "/api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export/import",
                send: Send::Choice {
                    form: r#"{"repository":"the repositoryId of a diverged export in exports; this brings the other host's commits into Our Git, or into a branch there when they conflict, and overwrites nothing"}"#,
                    name: "repository",
                    ids: importable_exports,
                    request: None,
                },
                offered: |read| !importable_exports(read).is_empty(),
                extra: Extra {
                    receipt: &["import"],
                    changed: |answer| {
                        ["fast_forwarded", "merged", "conflict"]
                            .contains(&answer["import"]["outcome"].as_str().unwrap_or_default())
                    },
                    ..Extra::NONE
                },
            },
        ],
        withhold: &[
            "/github/githubWaitingAuthorizations",
            "/github/installations",
            "/github/repositories",
        ],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Source),
    },
    Page {
        key: "telemetry",
        scope: Scope::Project,
        label: "Telemetry",
        search_words: &[
            "telemetry",
            "signals",
            "ingest",
            "telemetry credentials",
            "otel",
            "handoff",
            "hand-off",
            "start work",
            "incident",
            "incidents",
            "otlp",
            "observability",
            "github issues",
        ],
        who: Who::ProjectAction("read"),
        router: crate::signal_discovery::router,
        read: "/api/v1/organizations/{org}/projects/{project}/telemetry/github",
        fields: &[],
        also: &[
            Also {
                name: "credentials",
                loads: Loads::AsService,
                router: crate::telemetry::router,
                read: "/api/v1/organizations/{org}/projects/{project}/telemetry?view=credentials",
                fields: &[],
            },
            Also {
                name: "handoff",
                loads: Loads::WithPage,
                router: crate::signal_discovery::router,
                read: "/api/v1/organizations/{org}/projects/{project}/telemetry/handoff",
                fields: &[],
            },
            Also {
                name: "incidentDestinations",
                loads: Loads::Once(production_application),
                router: crate::telemetry::router,
                read: "/api/v1/organizations/{org}/projects/{project}/telemetry/incident-destinations",
                fields: &[],
            },
        ],
        // A credential is revoked through `update signals/credentials/<credentialId>/revocation`,
        // which takes a key, and one is created only in Studio, where its token is shown once.
        // Turning the hand-off, Start work or GitHub intake on sets up work that runs in the
        // person's name with nobody watching, so only switching them off is a change here.
        // Changing intake's routes while it is on makes the saver its owner, so that stays too.
        writes: &[
            Write {
                name: "handoff-off",
                router: crate::signal_discovery::router,
                method: Method::DELETE,
                path: "/api/v1/organizations/{org}/projects/{project}/telemetry/handoff",
                send: Send::Fixed(None),
                offered: handoff_turn_off,
                extra: Extra::NONE,
            },
            Write {
                name: "start-work",
                router: crate::signal_discovery::router,
                method: Method::PUT,
                path: "/api/v1/organizations/{org}/projects/{project}/telemetry/handoff/start-work",
                send: Send::Fixed(Some(r#"{"on":false}"#)),
                offered: handoff_start_work_on,
                extra: Extra::NONE,
            },
            Write {
                name: "github",
                router: crate::signal_discovery::router,
                method: Method::PUT,
                path: "/api/v1/organizations/{org}/projects/{project}/telemetry/github",
                send: Send::Form {
                    form: r#"{"repositoryId":"a repositoryId from repositories whose intake is enabled; this switches it off","routes":"that repository's routes object exactly as the read shows it"}"#,
                    fixed: Some(r#"{"enabled":false}"#),
                    fits: github_intake_on_fits,
                    whole: true,
                },
                offered: github_intake_on,
                extra: Extra::NONE,
            },
            Write {
                name: "incident-destinations",
                router: crate::telemetry::router,
                method: Method::PUT,
                path: "/api/v1/organizations/{org}/projects/{project}/telemetry/incident-destinations",
                send: Send::Form {
                    form: r#"{"notifyAdmins":"true or false: Slack messages to this instance's admins when a production incident opens","notifyAdders":"true or false: a Slack message to whoever added the application","channel":"an id from incidentDestinations.channels, the channel already chosen, or null for none. Leave at least one of the three on"}"#,
                    fixed: None,
                    fits: incident_channel_fits,
                    whole: true,
                },
                offered: incident_destinations_offered,
                extra: Extra {
                    own: Some(nobody_told),
                    ..Extra::NONE
                },
            },
        ],
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Telemetry),
    },
    Page {
        key: "knowledge",
        scope: Scope::Project,
        label: "Knowledge dreaming",
        search_words: &[
            "knowledge",
            "dreaming",
            "knowledge maintenance",
            "comparisons",
            "manual review",
            "background review",
        ],
        who: Who::ProjectAction("manage_access"),
        router: crate::knowledge_files::router,
        read: "/api/v1/projects/{project}/knowledge/maintenance?permissionOnly=true",
        fields: &[
            "enabled",
            "comparisons",
            "canChange",
            "activeRun",
            "cooldownUntil",
            "lastReview",
        ],
        also: &[],
        writes: &[
            Write {
                name: "dreaming",
                router: crate::knowledge_files::router,
                method: Method::PUT,
                path: "/api/v1/projects/{project}/knowledge/maintenance?permissionOnly=true",
                send: Send::Form {
                    form: r#"{"enabled":"required: true or false","comparisons":"required: the comparisons the read shows; this switch keeps the stored number"}"#,
                    fixed: None,
                    fits: any_fields,
                    whole: false,
                },
                offered: knowledge_changeable,
                extra: Extra::NONE,
            },
            Write {
                name: "comparisons",
                router: crate::knowledge_files::router,
                method: Method::PUT,
                path: "/api/v1/projects/{project}/knowledge/maintenance",
                send: Send::Form {
                    form: r#"{"enabled":"required: the enabled the read shows","comparisons":"required: 1 to 12 per review"}"#,
                    fixed: None,
                    fits: knowledge_switch_kept,
                    whole: true,
                },
                offered: knowledge_comparisons,
                extra: Extra::NONE,
            },
            Write {
                name: "run",
                router: crate::knowledge_files::router,
                method: Method::POST,
                path: "/api/v1/projects/{project}/knowledge/maintenance/run",
                send: Send::Shown {
                    request: "{}",
                    shown: knowledge_last_review,
                },
                offered: knowledge_run,
                extra: Extra::NONE,
            },
        ],
        withhold: &["/activeRun/id", "/activeRun/deferredReason"],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Knowledge),
    },
    Page {
        key: "access",
        scope: Scope::Project,
        label: "Project access",
        search_words: &[
            "permissions",
            "roles",
            "members",
            "member",
            "access",
            "project access",
            "grants",
            "who has access",
            "private project",
            "inheritance",
        ],
        who: Who::ProjectAction("manage_access"),
        router: crate::authz::router,
        read: "/api/v1/admin/organizations/{org}/projects/{project}/access-options",
        fields: &[],
        also: &[Also {
            name: "access",
            loads: Loads::WithPage,
            router: crate::authz::router,
            read: "/api/v1/admin/organizations/{org}/resources/{project}/access",
            fields: &[],
        }],
        writes: ACCESS_WRITES,
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Access),
    },
    Page {
        key: "inference/connections",
        scope: Scope::Instance,
        label: "Instance inference connections",
        search_words: &[
            "inference",
            "inference connections",
            "model providers",
            "api keys",
            "subscriptions",
        ],
        who: Who::Anyone,
        router: crate::providers::router,
        read: "/api/v1/providers",
        fields: &["connections", "canManageInstance"],
        also: &[Also {
            name: "library",
            loads: Loads::WithPage,
            router: crate::providers::router,
            read: "/api/v1/provider-library",
            fields: &["providers"],
        }],
        writes: INFERENCE_CONNECTION_WRITES,
        withhold: &[],
        hidden: Some(instance_inference_connections),
        reach: Reach::Grant,
        link: Link::Tab(SettingsPage::InstanceInference, "connections"),
    },
    Page {
        key: "inference/models",
        scope: Scope::Instance,
        label: "Instance inference models",
        search_words: &[
            "inference",
            "models",
            "model",
            "default model",
            "model defaults",
            "reasoning",
            "decisions model",
        ],
        who: Who::Anyone,
        router: crate::provider_models::router,
        read: "/api/v1/models/settings",
        fields: &[],
        also: &[],
        writes: INSTANCE_MODEL_WRITES,
        withhold: &["/administrators"],
        hidden: Some(instance_inference_models),
        reach: Reach::Grant,
        link: Link::Tab(SettingsPage::InstanceInference, "models"),
    },
    Page {
        key: "inference/connections",
        scope: Scope::Personal,
        label: "Personal inference connections",
        search_words: &[
            "inference",
            "inference connections",
            "model providers",
            "api keys",
            "subscriptions",
        ],
        who: Who::Anyone,
        router: crate::providers::router,
        read: "/api/v1/providers",
        fields: &["connections", "canManageInstance"],
        also: &[Also {
            name: "library",
            loads: Loads::WithPage,
            router: crate::providers::router,
            read: "/api/v1/provider-library",
            fields: &["providers"],
        }],
        writes: INFERENCE_CONNECTION_WRITES,
        withhold: &[],
        hidden: Some(personal_inference_connections),
        reach: Reach::Grant,
        link: Link::Tab(SettingsPage::PersonalInference, "connections"),
    },
    Page {
        key: "inference/models",
        scope: Scope::Personal,
        label: "Personal inference models",
        search_words: &[
            "inference",
            "models",
            "model",
            "default model",
            "model defaults",
            "reasoning",
            "coding agent",
        ],
        who: Who::Anyone,
        router: crate::provider_models::router,
        read: "/api/v1/models/settings",
        fields: &[],
        also: &[Also {
            name: "providers",
            loads: Loads::WithPage,
            router: crate::providers::router,
            read: "/api/v1/providers",
            fields: &["connections"],
        }],
        writes: PERSONAL_MODEL_WRITES,
        withhold: &["/administrators"],
        hidden: Some(personal_inference_models),
        reach: Reach::Grant,
        link: Link::Tab(SettingsPage::PersonalInference, "models"),
    },
    Page {
        key: "source",
        scope: Scope::Personal,
        label: "My source connections",
        search_words: &[
            "github",
            "git",
            "my github",
            "github account",
            "link github",
            "git connections",
            "git tokens",
            "personal source",
        ],
        who: Who::Anyone,
        router: crate::github::router,
        read: "/api/v1/github/account",
        fields: &[],
        also: &[Also {
            name: "gitConnections",
            loads: Loads::WithPage,
            router: crate::agent_access::router,
            read: "/api/v1/git-connections",
            fields: &[],
        }],
        writes: &[],
        withhold: &["/githubWaitingAuthorizations"],
        hidden: Some(live_git_connections),
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::PersonalSource),
    },
    Page {
        key: "security",
        scope: Scope::Personal,
        label: "Security",
        search_words: &[
            "security",
            "password",
            "passkeys",
            "passkey",
            "authenticator",
            "two-factor",
            "2fa",
            "connected accounts",
            "account id",
        ],
        who: Who::Anyone,
        router: crate::auth::identity_admin::router,
        read: "/api/v1/identity/me/password",
        fields: &[],
        also: &[],
        writes: &[],
        withhold: &[],
        hidden: None,
        reach: Reach::Person,
        link: Link::Page(SettingsPage::PersonalSecurity),
    },
    Page {
        key: "agents/connections",
        scope: Scope::Personal,
        label: "Agent connections",
        search_words: &[
            "notification",
            "connections",
            "bearer token",
            "direct messages",
            "agents",
            "my agents",
            "connected clients",
            "agent project reach",
            "last used",
            "notifications",
            "webhooks",
            "webhook",
            "slack",
            "mcp",
        ],
        who: Who::Anyone,
        router: crate::agent_access::router,
        read: "/api/v1/agent-connections",
        fields: &[
            "connections",
            "mcpUrl",
            "connectGuideUrl",
            "browserOnlyOrgIds",
            "oauthClients",
            "levels",
        ],
        also: &[
            Also {
                name: "updates",
                loads: Loads::WithPage,
                router: crate::system_mcp::events::updates::router,
                read: "/api/v1/organizations/{org}/updates",
                fields: &[
                    "setUp",
                    "declined",
                    "destinations",
                    "lastDeliveredAt",
                    "slack",
                ],
            },
            Also {
                name: "slackDirectMessages",
                loads: Loads::WithPage,
                router: crate::chat::mine::router,
                read: "/api/v1/organizations/{org}/chat/slack/direct-messages",
                fields: &[
                    "installed",
                    "linked",
                    "enabled",
                    "adminEnabled",
                    "profile",
                    "workspaceName",
                    "appName",
                    "openInSlackUrl",
                ],
            },
        ],
        writes: AGENT_CONNECTION_WRITES,
        withhold: &["/updates/destinations/*/lastDeliveryError"],
        hidden: None,
        reach: Reach::Covered(covered_agent_connections),
        link: Link::Page(SettingsPage::PersonalAgents),
    },
    Page {
        key: "alerts",
        scope: Scope::Instance,
        label: "Alerts",
        search_words: &[
            "alert",
            "notifications",
            "alerts",
            "telemetry alerts",
            "alert destinations",
            "webhooks",
            "notify",
        ],
        who: Who::Anyone,
        router: crate::alerts::router,
        read: "/api/v1/alerts",
        fields: &["items", "agents", "projects", "destinations"],
        also: &[],
        writes: ALERT_WRITES,
        withhold: &[
            "/items/*/lastDeliveryError",
            "/items/*/agentId",
            "/agents/*/id",
        ],
        hidden: None,
        reach: Reach::Covered(covered_alerts),
        link: Link::Page(SettingsPage::InstanceAlerts),
    },
    Page {
        key: "build-providers",
        scope: Scope::Instance,
        label: "Build providers",
        search_words: &[
            "build",
            "builds",
            "build providers",
            "build machines",
            "dagger",
            "build concurrency",
            "build platforms",
        ],
        who: Who::InstallationAdministrator,
        router: crate::providers::infrastructure::router,
        read: "/api/v1/infrastructure/builds",
        fields: &[],
        also: &[Also {
            name: "networks",
            loads: Loads::WithPage,
            router: crate::providers::infrastructure::router,
            read: "/api/v1/infrastructure/networks",
            fields: &["connections"],
        }],
        writes: BUILD_PROVIDER_WRITES,
        withhold: &[],
        hidden: Some(build_network_choices),
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::InstanceBuildProviders),
    },
    Page {
        key: "networks",
        scope: Scope::Instance,
        label: "Networks",
        search_words: &[
            "networks",
            "network",
            "private network",
            "tailnet",
            "network connections",
        ],
        who: Who::InstallationAdministrator,
        router: crate::providers::infrastructure::router,
        read: "/api/v1/infrastructure/networks",
        fields: &[],
        also: &[],
        writes: NETWORK_WRITES,
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::InstanceNetworks),
    },
    Page {
        key: "secrets",
        scope: Scope::Instance,
        label: "Secret keys",
        search_words: &[
            "secrets",
            "secret keys",
            "encryption keys",
            "encryption key",
            "key rotation",
            "app secrets",
        ],
        who: Who::InstallationAdministrator,
        router: crate::variables::router,
        read: "/api/v1/admin/secret-keys",
        fields: &[],
        also: &[],
        writes: &[],
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::InstanceSecrets),
    },
    Page {
        key: "source",
        scope: Scope::Instance,
        label: "Instance source",
        search_words: &[
            "source",
            "instance source",
            "github app",
            "github",
            "connect github",
            "callback url",
        ],
        who: Who::InstallationAdministrator,
        router: crate::github::router,
        read: "/api/v1/admin/github/app",
        fields: &[],
        also: &[],
        writes: &[],
        withhold: &[],
        hidden: None,
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::InstanceSource),
    },
    updates::PAGE,
];

/// The organization overview that the Business units, Projects, Groups, Roles, Activity and
/// People pages each show part of.
const OVERVIEW: &str = "/api/v1/admin/organizations/{org}";

/// The organization's identity overview that the People and Sign-in pages each show part of.
const IDENTITY: &str = "/api/v1/identity/{org}";

const WHOLE_ORGANIZATION: &str = "This page covers every project in the organization, and this connection reaches only some of them. Open it in signed-in Studio.";
pub(super) const SIGN_IN: &str = "This needs a recent sign-in. Open the page in signed-in Studio.";
const OWN_SESSION: &str = "This page shows the person's own sign-in methods and opens only in their own signed-in Studio.";
const NOT_SET_UP: &str = "This part of the page isn't set up on this installation.";

/// The page `setting` is on or changes, by its own label.
pub(super) fn label(scope: &str, setting: &str) -> Option<&'static str> {
    PAGES
        .iter()
        .find(|page| page.scope.as_str() == scope && super::names(page.key, setting))
        .map(|page| page.label)
}

pub(super) fn find(caller: Caller<'_>, key: &str) -> Option<&'static Page> {
    PAGES
        .iter()
        .find(|page| page.scope == caller.target.scope() && page.key == key)
}

fn find_write(caller: Caller<'_>, key: &str) -> Option<(&'static Page, &'static Write)> {
    let (key, name) = key.rsplit_once('/')?;
    let page = find(caller, key)?;
    Some((page, page.writes.iter().find(|write| write.name == name)?))
}

/// The page as a search hit, without its value, or `None` when the person cannot open it.
pub(super) async fn found(
    state: &AppState,
    caller: Caller<'_>,
    page: &Page,
) -> AppResult<Option<Value>> {
    if !opens(state, caller, page).await? {
        return Ok(None);
    }
    let mut entry = entry(state, caller, page);
    if matches!(page.reach, Reach::Person) {
        needs_person(&mut entry, OWN_SESSION);
    } else if !reaches(state, grant(caller)?, page).await? {
        needs_person(&mut entry, WHOLE_ORGANIZATION);
    }
    Ok(Some(entry))
}

pub(super) async fn read(state: &AppState, caller: Caller<'_>, page: &Page) -> AppResult<Value> {
    let mut entry = entry(state, caller, page);
    if matches!(page.reach, Reach::Person) {
        needs_person(&mut entry, OWN_SESSION);
        return Ok(entry);
    }
    if !reaches(state, grant(caller)?, page).await? {
        if !opens(state, caller, page).await? {
            return Err(AppError::NotFound);
        }
        needs_person(&mut entry, WHOLE_ORGANIZATION);
        return Ok(entry);
    }
    let (status, mut value) =
        call(state, caller, page.router, Method::GET, page.read, None).await?;
    if !status.is_success() {
        return match refusal(status, &value) {
            AppError::ReauthenticationRequired | AppError::Unauthorized => {
                needs_person(&mut entry, SIGN_IN);
                Ok(entry)
            }
            AppError::Forbidden => Err(AppError::NotFound),
            error => Err(error),
        };
    }
    keep(&mut value, page.fields, page.key)?;
    for also in page.also {
        if let Loads::Once(shown) = also.loads
            && !shown(&value)
        {
            continue;
        }
        let (status, mut more) =
            call(state, caller, also.router, Method::GET, also.read, None).await?;
        if !status.is_success() {
            match refusal(status, &more) {
                AppError::Forbidden
                | AppError::NotFound
                | AppError::Unavailable(_)
                | AppError::NotConfigured(_) => more = Value::Null,
                AppError::Unauthorized | AppError::Invalid(_)
                    if matches!(also.loads, Loads::AsService) =>
                {
                    more = Value::Null;
                }
                error if matches!(also.loads, Loads::Once(_)) => {
                    tracing::warn!(%error, page = page.key, part = also.name, "Settings page part did not load");
                    more = Value::Null;
                }
                AppError::ReauthenticationRequired | AppError::Unauthorized => {
                    needs_person(&mut entry, SIGN_IN);
                    return Ok(entry);
                }
                error => return Err(error),
            }
        } else if keep(&mut more, also.fields, page.key).is_err() {
            more = Value::Null;
        }
        if !value.is_object() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "Settings page {} answered without its fields",
                page.key
            )));
        }
        value[also.name] = more;
    }
    for pointer in page.withhold {
        withhold(&mut value, pointer.trim_start_matches('/').split('/'));
    }
    if let Some(hidden) = page.hidden {
        hidden(&mut value);
    }
    if let Reach::Covered(narrow) = page.reach {
        let grant = grant(caller)?;
        let covered = studio_identity::agent_access::covered_projects(state, grant)
            .await?
            .into_iter()
            .map(|project| project.id)
            .collect();
        let whole = covers_organization(state, grant).await?;
        narrow(&mut value, grant.org_id, &covered, whole);
    }
    withhold_secrets(&mut value);
    let whole = !page
        .writes
        .iter()
        .any(|write| write.extra.whole_organization)
        || covers_organization(state, grant(caller)?).await?;
    let mut offered = Vec::new();
    for write in page.writes {
        if (write.offered)(&value)
            && (whole || !write.extra.whole_organization)
            && organization_allows(state, caller, write).await?
        {
            offered.push(write);
        }
    }
    if !offered.is_empty() {
        let key = |write: &Write| format!("{}/{}", page.key, write.name);
        entry["changes"] = json!(offered.iter().map(|write| key(write)).collect::<Vec<_>>());
        let forms: serde_json::Map<_, _> = offered
            .iter()
            .filter_map(|write| match write.send {
                Send::Form { form, .. } | Send::Choice { form, .. } => {
                    Some((key(write), serde_json::from_str(form).ok()?))
                }
                Send::Shown { shown, .. } => Some((key(write), shown(&value))),
                Send::Fixed(_) => None,
            })
            .collect();
        if !forms.is_empty() {
            entry["forms"] = Value::Object(forms);
        }
    }
    if let Some(stays) = stays_with_person(state.config.origin(), page, &value) {
        entry["withPerson"] = stays.into();
    } else if offered.is_empty() && !page.writes.is_empty() {
        let url = entry["url"].as_str().unwrap_or_default();
        entry["withPerson"] = format!(
            "This page offers this connection no change now. Give the person {url} to see why."
        )
        .into();
    }
    entry["value"] = value;
    Ok(entry)
}

/// What the person does on the page itself, or through another path here, and why, so a control
/// `changes` lacks doesn't read as missing.
fn stays_with_person(origin: &str, page: &Page, value: &Value) -> Option<String> {
    let stays = match (page.scope, page.key) {
        (Scope::Personal | Scope::Organization, "source")
            if value["configured"] == false && value["unusable"].is_null() =>
        {
            return Some(format!(
                "This installation has no GitHub App, so a GitHub account listed here isn't in use. An installation administrator sets one up at {}. Git tokens are created and revoked at {}.",
                SettingsPage::InstanceSource.url(origin),
                SettingsPage::PersonalSource.url(origin),
            ));
        }
        (Scope::Personal | Scope::Instance, "inference/connections") => {
            "Adding a provider or replacing its key is done on the page, because it carries a secret."
        }
        (Scope::Personal, "source") => {
            "Connect or reconnect GitHub with update github/account. Done on the page: creating a Git token, which is shown once, and revoking one or disconnecting GitHub, which reaches the person's other organizations."
        }
        (Scope::Personal, "agents/connections") => {
            "Done on the page: adding an agent, changing its projects, a new token, and a webhook's address or single test."
        }
        (Scope::Instance, "alerts") => {
            "Done on the page: adding, replacing or removing a destination, a first alert on an unused destination, and alerts that notify an agent."
        }
        (Scope::Instance, "build-providers") => {
            "Done on the page: adding a provider, which carries its credentials, and registered Macs."
        }
        (Scope::Instance, "networks") => {
            "Adding a network is done on the page, because it carries its key."
        }
        (Scope::Instance, "source") => {
            "Setting up, replacing or disconnecting the GitHub App is done on the page, because it needs the person's own sign-in."
        }
        (Scope::Organization, "people") => {
            "Invite someone with create invitations, and change or revoke an invitation with update invitations. Done on the page: recovery links, new accounts with a password, and revoking a member's Git tokens."
        }
        (Scope::Organization, "projects") => "Add a project with create source/project.",
        (Scope::Organization, "roles") => {
            "Editing a role is done on the page, because it can change this person's own access."
        }
        (Scope::Organization, "sign-in") => {
            "Adding a provider is done on the page, because it carries a secret."
        }
        (Scope::Organization, "agents") => {
            "Connecting Slack or replacing its credentials is done on the page."
        }
        (Scope::Organization, "source") if value["configured"] == true => {
            "Connect a GitHub account with update github/installations."
        }
        (Scope::Organization, "usage") => {
            "This is the current month; the page shows earlier ones. When billed is false this instance shows no costs, and decisions is only what the chat bot spent deciding whether to answer, not all AI use."
        }
        (Scope::Project, "source") => {
            "Choose GitHub repositories with update source/repositories. The older source/export paths refuse when the project has more than one repository; the changes here name one. Done on the page: turning on two-way sync, importing after the other host's branch was rewritten, adding a Built-in Git repository this project doesn't have, finishing an unfinished one, importing a repository, connecting or replacing an export, and force sync."
        }
        (Scope::Project, "telemetry") => {
            "handoff-off stops Chief analyzing new incidents; start-work only stops it starting a sandbox for them. Done on the page: turning on the hand-off, Start work or GitHub intake, changing its routes, adding an application, and storing a new application's token, which is shown once. Revoke an application with update signals/credentials/<credentialId>/revocation."
        }
        _ => return None,
    };
    Some(stays.to_owned())
}

/// `None` when `key` names no change of a page in the caller's scope. A page change saves
/// as the page does, so a precondition it would ignore is refused instead.
pub(super) async fn update(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    value: Option<&str>,
    expected: Option<&str>,
) -> Option<AppResult<Value>> {
    let (page, write) = find_write(caller, key)?;
    if expected.is_some() {
        return Some(Err(AppError::Invalid(
            "A page change takes no expectedValue. The last save wins, unless the change's form asks for a version or revision: then an out-of-date one is refused."
                .into(),
        )));
    }
    Some(change(state, caller, key, page, write, value).await)
}

/// The page's own write, as the person's button sends it: the route decides, exactly as it
/// does when the person presses the button again. It answers with the page as it now reads,
/// or, when the page or its route needs the person's recent sign-in, as the read does then.
async fn change(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    page: &Page,
    write: &Write,
    value: Option<&str>,
) -> AppResult<Value> {
    match send(state, caller, key, page, write, value).await {
        Err(AppError::ReauthenticationRequired) => {
            let mut entry = entry(state, caller, page);
            needs_person(&mut entry, SIGN_IN);
            Ok(entry)
        }
        answer => answer,
    }
}

async fn send(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    page: &Page,
    write: &Write,
    value: Option<&str>,
) -> AppResult<Value> {
    let body = match (&write.send, value) {
        (Send::Fixed(body), None) => body.map(str::to_owned),
        (Send::Fixed(_), Some(_)) => {
            return Err(AppError::Invalid("This change takes no value.".into()));
        }
        (Send::Form { .. } | Send::Shown { .. } | Send::Choice { .. }, Some(form))
            if serde_json::from_str::<Value>(form).is_ok_and(|form| form.is_object()) =>
        {
            Some(form.to_owned())
        }
        (Send::Form { .. }, _) => {
            return Err(AppError::Invalid(
                "Send the page's form as a JSON object, shaped as the read's forms show.".into(),
            ));
        }
        (Send::Shown { .. }, _) => {
            return Err(AppError::Invalid(
                "Send back what the read's forms show for this change, as the person confirmed it."
                    .into(),
            ));
        }
        (Send::Choice { .. }, _) => {
            return Err(AppError::Invalid(
                "Send the id of the item the person chose, as the read's forms show.".into(),
            ));
        }
    };
    // A form naming none of the page's fields would leave a route to its defaults, which can
    // clear what the page shows.
    if let (
        Send::Form {
            form, whole: false, ..
        },
        Some(body),
    ) = (&write.send, &body)
        && !names_a_field(form, body)
    {
        return Err(AppError::Invalid(
            "Send the page's form with the fields the read's forms show.".into(),
        ));
    }
    let grant = grant(caller)?;
    if !reaches(state, grant, page).await?
        || (write.extra.whole_organization && !covers_organization(state, grant).await?)
    {
        return Err(AppError::Forbidden);
    }
    let mut path = write.path.to_owned();
    let body = match write.send {
        Send::Shown { request, shown } => {
            let confirmed = body.as_deref().unwrap_or_default();
            let (read, request) =
                still_shown(state, caller, page, write, request, shown, confirmed).await?;
            not_own(grant, write, &read, &serde_json::Map::new())?;
            Some(request)
        }
        Send::Choice {
            form,
            name,
            ids,
            request,
        } => {
            let (chosen, rest) = chosen_id(form, name, body.as_deref().unwrap_or_default())?;
            let read = still_chosen(state, caller, page, write, ids, &chosen).await?;
            let mut sent = rest.clone();
            sent.insert(name.to_owned(), chosen.clone());
            not_own(grant, write, &read, &sent)?;
            path = path.replace(&format!("{{{name}}}"), &path_segment(&chosen)?);
            request
                .map(|request| with_fixed(write, rest, request))
                .transpose()?
        }
        Send::Form {
            form,
            fixed,
            fits,
            whole,
        } => {
            let sent = body.as_deref().unwrap_or_default();
            let mut fields = if whole {
                whole_form(form, sent)?
            } else {
                serde_json::from_str(sent).map_err(|_| {
                    AppError::Invalid("Send the page's form as a JSON object.".into())
                })?
            };
            let read = offered_now(state, caller, page, write).await?;
            if !fits(&read, &fields) {
                return Err(AppError::Conflict(
                    if whole {
                        "The page doesn't show that choice now. Read the page again."
                    } else {
                        "The page doesn't show that part now. Read the page again."
                    }
                    .into(),
                ));
            }
            not_own(grant, write, &read, &fields)?;
            if whole {
                for name in
                    path_names(write.path).filter(|name| !matches!(*name, "org" | "project"))
                {
                    if let Some(id) = fields.remove(name) {
                        path = path.replace(&format!("{{{name}}}"), &path_segment(&id)?);
                    }
                }
                Some(match fixed {
                    Some(fixed) => {
                        let fixed = fixed
                            .replace("{org}", &grant.org_id.to_string())
                            .replace("{project}", &project(caller, grant).to_string());
                        with_fixed(write, fields, &fixed)?
                    }
                    None => Value::Object(fields).to_string(),
                })
            } else {
                body
            }
        }
        Send::Fixed(_) => {
            offered_now(state, caller, page, write).await?;
            body
        }
    };
    let (status, answered) = call(
        state,
        caller,
        write.router,
        write.method.clone(),
        &path,
        body.as_deref(),
    )
    .await?;
    if !status.is_success() {
        return Err(match refusal(status, &answered) {
            AppError::Unauthorized => AppError::ReauthenticationRequired,
            error => error,
        });
    }
    let happened = (write.extra.changed)(&answered);
    // The route has run: a failed audit must not turn it into a reported failure.
    if let Err(error) = studio_identity::agent_access::audit_operation_on(
        state,
        grant,
        super::UPDATE,
        &Value::Null,
        super::audit_subject(page.scope.as_str(), key),
        happened,
    )
    .await
    {
        tracing::error!(%error, setting = key, "Settings page change applied but not audited");
    }
    // The route's own answer can carry more than the page shows, so the change answers with
    // the page as it reads now, through the same filters as a read.
    let answer = match read(state, caller, page).await {
        Ok(entry) => entry.get("value").cloned().unwrap_or(Value::Null),
        Err(error) => {
            tracing::warn!(%error, setting = key, "Settings page changed but not read back");
            Value::Null
        }
    };
    let mut changed = json!({"key": key, "changed": happened, "answer": answer});
    if !write.extra.receipt.is_empty() {
        changed["receipt"] = write
            .extra
            .receipt
            .iter()
            .map(|field| ((*field).to_owned(), answered[*field].clone()))
            .collect::<serde_json::Map<_, _>>()
            .into();
    }
    if let Some(url) = write
        .extra
        .link
        .and_then(|link| link(state.config.origin(), &answered))
    {
        changed["url"] = url.into();
    }
    Ok(changed)
}

/// The page as the agent reads it now, while it still offers `write`.
async fn offered_now(
    state: &AppState,
    caller: Caller<'_>,
    page: &Page,
    write: &Write,
) -> AppResult<Value> {
    // A read hides a page the person can't open; a change on it is refused, as before.
    let entry = read(state, caller, page)
        .await
        .map_err(|error| match error {
            AppError::NotFound => AppError::Forbidden,
            error => error,
        })?;
    if entry["reason"] == SIGN_IN {
        return Err(AppError::ReauthenticationRequired);
    }
    let value = entry.get("value").cloned().unwrap_or(Value::Null);
    if value.is_null()
        || !(write.offered)(&value)
        || !organization_allows(state, caller, write).await?
    {
        return Err(AppError::Conflict(
            "The page doesn't offer this change now. Read the page again.".into(),
        ));
    }
    Ok(value)
}

/// Whether `body` holds at least one of the fields `form` names.
fn names_a_field(form: &str, body: &str) -> bool {
    let (Ok(Value::Object(form)), Ok(Value::Object(body))) = (
        serde_json::from_str::<Value>(form),
        serde_json::from_str::<Value>(body),
    ) else {
        return false;
    };
    body.keys().any(|field| form.contains_key(field))
}

/// The `{name}` parameters in `path`.
fn path_names(path: &str) -> impl Iterator<Item = &str> {
    path.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
}

/// `fields` with what the page itself sends laid over them, so the page's own keys win.
fn with_fixed(
    write: &Write,
    mut fields: serde_json::Map<String, Value>,
    fixed: &str,
) -> AppResult<String> {
    let Ok(Value::Object(fixed)) = serde_json::from_str::<Value>(fixed) else {
        return Err(AppError::Internal(anyhow::anyhow!(
            "{} sends no object",
            write.name
        )));
    };
    fields.extend(fixed);
    Ok(Value::Object(fields).to_string())
}

/// The body when it holds exactly the fields `form` names.
fn whole_form(form: &str, body: &str) -> AppResult<serde_json::Map<String, Value>> {
    let Ok(Value::Object(form)) = serde_json::from_str::<Value>(form) else {
        return Err(AppError::Internal(anyhow::anyhow!(
            "a form that isn't an object"
        )));
    };
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(body))
            if body.len() == form.len() && body.keys().all(|key| form.contains_key(key)) =>
        {
            Ok(body)
        }
        _ => Err(AppError::Invalid(
            "Send every field the read's forms show for this change, and only those.".into(),
        )),
    }
}

/// The id in a choice's form, and the form's other fields the body sent.
fn chosen_id(
    form: &str,
    name: &str,
    body: &str,
) -> AppResult<(Value, serde_json::Map<String, Value>)> {
    let fields = match serde_json::from_str::<Value>(form) {
        Ok(Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(mut body))
            if body.contains_key(name) && body.keys().all(|key| fields.contains_key(key)) =>
        {
            let chosen = body.remove(name).unwrap_or_default();
            Ok((chosen, body))
        }
        _ => Err(AppError::Invalid(format!(
            "Send {name}, the id of the item the person chose, with only the fields the read's forms show."
        ))),
    }
}

/// Refuses a change that stays with the person the connection acts for.
fn not_own(
    grant: &Grant,
    write: &Write,
    read: &Value,
    fields: &serde_json::Map<String, Value>,
) -> AppResult<()> {
    match write
        .extra
        .own
        .and_then(|own_access| own_access(read, fields, grant))
    {
        Some(refusal) => Err(AppError::Invalid(refusal.into())),
        None => Ok(()),
    }
}

pub(crate) const OWN_ACCESS: &str =
    "This would change your own access. Make that change yourself in Studio.";

/// Whether a sent id names the connection's own person, however the id is written.
fn same_person(sent: Option<&Value>, grant: &Grant) -> bool {
    same_id(sent, grant.actor_id)
}

fn same_id(sent: Option<&Value>, id: Uuid) -> bool {
    sent.and_then(Value::as_str)
        .and_then(|text| Uuid::parse_str(text).ok())
        == Some(id)
}

/// The page as it reads now, while it still shows the button beside the chosen item.
async fn still_chosen(
    state: &AppState,
    caller: Caller<'_>,
    page: &Page,
    write: &Write,
    ids: fn(&Value) -> Vec<Value>,
    chosen: &Value,
) -> AppResult<Value> {
    let read = offered_now(state, caller, page, write).await?;
    if ids(&read).contains(chosen) {
        Ok(read)
    } else {
        Err(AppError::Conflict(
            "The page doesn't show that item now. Read it again and confirm with the person."
                .into(),
        ))
    }
}

/// A chosen item's id as one path segment: a number, or letters, digits and `-`.
fn path_segment(id: &Value) -> AppResult<String> {
    let segment = match id {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    };
    if segment.is_empty()
        || !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(AppError::Internal(anyhow::anyhow!(
            "a page's choice has no usable id"
        )));
    }
    Ok(segment)
}

/// The request a shown button sends, built from the page as the person sees it now.
async fn still_shown(
    state: &AppState,
    caller: Caller<'_>,
    page: &Page,
    write: &Write,
    request: &str,
    shown: fn(&Value) -> Value,
    confirmed: &str,
) -> AppResult<(Value, String)> {
    let read = offered_now(state, caller, page, write).await?;
    let now = shown(&read);
    if serde_json::from_str::<Value>(confirmed).ok().as_ref() != Some(&now) {
        return Err(AppError::Conflict(
            "The page shows something else now. Read it again and confirm with the person.".into(),
        ));
    }
    let mut request: Value = serde_json::from_str(request)
        .map_err(|error| AppError::Internal(anyhow::anyhow!(error)))?;
    if let (Some(request), Value::Object(now)) = (request.as_object_mut(), now) {
        request.extend(now);
    }
    Ok((read, request.to_string()))
}

/// Whether the person can open the page, without changing anything: the route's own answer
/// when its read has no side effects, else the action its handler checks. A page that fails
/// for another reason still opens: its read reports why.
async fn opens(state: &AppState, caller: Caller<'_>, page: &Page) -> AppResult<bool> {
    let grant = grant(caller)?;
    match page.who {
        Who::Route => {
            let (status, body) =
                call(state, caller, page.router, Method::GET, page.read, None).await?;
            Ok(match status {
                StatusCode::FORBIDDEN => body["code"] == "reauthentication_required",
                StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND => false,
                _ => true,
            })
        }
        Who::InstallationAdministrator => {
            crate::auth::identity::installation_administrator(&state.pool, grant.actor_id).await
        }
        Who::Anyone => Ok(true),
        Who::OrganizationAction(action) => allows(state, grant, grant.org_id, action).await,
        Who::ProjectAction(action) => allows(state, grant, project(caller, grant), action).await,
    }
}

/// Whether the person holds the organization action `write` needs, when it names one.
async fn organization_allows(
    state: &AppState,
    caller: Caller<'_>,
    write: &Write,
) -> AppResult<bool> {
    match write.extra.organization_action {
        Some(action) => {
            let grant = grant(caller)?;
            allows(state, grant, grant.org_id, action).await
        }
        None => Ok(true),
    }
}

async fn allows(state: &AppState, grant: &Grant, resource: Uuid, action: &str) -> AppResult<bool> {
    match state
        .authz
        .check(grant.actor_id, grant.org_id, resource, action)
        .await
    {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// The project a call runs against: the one the caller named, else the connection's own.
fn project(caller: Caller<'_>, grant: &Grant) -> Uuid {
    match caller.target {
        Target::Project(project) => project,
        _ => grant.project_id,
    }
}

fn grant<'a>(caller: Caller<'a>) -> AppResult<&'a Grant> {
    match caller.authority {
        Authority::Agent(grant) => Ok(grant),
        Authority::Browser(_) => Err(AppError::NotFound),
    }
}

/// The page's entry with its Studio link, for what stays with the person.
fn entry(state: &AppState, caller: Caller<'_>, page: &Page) -> Value {
    let origin = state.config.origin();
    let url = match (&page.link, caller.target) {
        (Link::Page(page), Target::Organization(organization)) => {
            page.organization_url(origin, organization)
        }
        (Link::Page(page), _) => page.url(origin),
        (Link::Tab(page, tab), _) => format!("{}?tab={tab}", page.url(origin)),
        (Link::Project(page), Target::Project(project)) => page.url(origin, project),
        (Link::Project(_), _) => crate::system_mcp::links::settings(origin, None),
    };
    json!({"key": page.key, "scope": page.scope, "label": page.label, "state": "readable", "url": url})
}

fn needs_person(entry: &mut Value, reason: &str) {
    entry["state"] = json!("needs_person");
    entry["reason"] = json!(reason);
}

/// Whether the connection may see what the page shows: a whole-organization page needs a
/// connection that covers every live project in the organization. A connection can't cover an
/// archived project, so the page still shows archived projects' names, grants, activity and
/// usage to a connection that covers every live one.
async fn reaches(state: &AppState, grant: &Grant, page: &Page) -> AppResult<bool> {
    match page.reach {
        Reach::Grant | Reach::Covered(_) | Reach::Person => Ok(true),
        Reach::WholeOrganization => covers_organization(state, grant).await,
    }
}

pub(crate) async fn covers_organization(state: &AppState, grant: &Grant) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM projects p WHERE p.org_id=$2 AND p.archived_at IS NULL AND NOT agent_connection_covers($1,p.id))",
    )
    .bind(grant.id)
    .bind(grant.org_id)
    .fetch_one(&state.pool)
    .await?)
}

/// The page's own route, run in-process as the connection's person. The organization and
/// project come from the connection, never from the agent.
async fn call(
    state: &AppState,
    caller: Caller<'_>,
    router: fn() -> Router<AppState>,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> AppResult<(StatusCode, Value)> {
    let person = caller.person(state).await?;
    let grant = grant(caller)?;
    let project = project(caller, grant);
    let path = path
        .replace("{org}", &grant.org_id.to_string())
        .replace("{project}", &project.to_string());
    let mut request = Request::builder().method(method).uri(path);
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let mut request = request
        .body(Body::from(body.unwrap_or_default().to_owned()))
        .map_err(|error| AppError::Internal(error.into()))?;
    request.extensions_mut().insert(person);
    let Ok(response) = router().with_state(state.clone()).oneshot(request).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 << 20)
        .await
        .map_err(|error| AppError::Internal(anyhow::anyhow!(error)))?;
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

/// The page route's refusal as the same error, keeping its sentence.
fn refusal(status: StatusCode, body: &Value) -> AppError {
    let message = body["error"].as_str().unwrap_or_default().to_owned();
    match status {
        StatusCode::UNAUTHORIZED => AppError::Unauthorized,
        StatusCode::NOT_IMPLEMENTED if message.is_empty() => {
            AppError::NotConfigured(NOT_SET_UP.into())
        }
        StatusCode::NOT_IMPLEMENTED => AppError::NotConfigured(message),
        StatusCode::FORBIDDEN if body["code"] == "reauthentication_required" => {
            AppError::ReauthenticationRequired
        }
        StatusCode::FORBIDDEN => AppError::Forbidden,
        StatusCode::NOT_FOUND => AppError::NotFound,
        // A body the route can't parse is refused before its handler runs, with no sentence.
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY if message.is_empty() => {
            AppError::Invalid(
                "The form doesn't match this change. Read the page again and follow its forms."
                    .into(),
            )
        }
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => AppError::Invalid(message),
        StatusCode::CONFLICT => AppError::Conflict(message),
        StatusCode::TOO_MANY_REQUESTS => AppError::TooMany(message),
        StatusCode::SERVICE_UNAVAILABLE => AppError::Unavailable(message),
        status => AppError::Internal(anyhow::anyhow!("Settings page route answered {status}")),
    }
}

/// Keeps only the top-level fields a page shows; all of them when it names none. A read
/// that is not an object cannot show them, so it is refused rather than passed through.
fn keep(value: &mut Value, fields: &[&str], page: &str) -> AppResult<()> {
    if fields.is_empty() {
        return Ok(());
    }
    let Value::Object(read) = value else {
        return Err(AppError::Internal(anyhow::anyhow!(
            "Settings page {page} answered without its fields"
        )));
    };
    read.retain(|field, _| fields.contains(&field.as_str()));
    Ok(())
}

/// Removes the field a pointer names, `*` standing for every element of an array.
fn withhold<'a>(value: &mut Value, mut path: impl Iterator<Item = &'a str> + Clone) {
    let Some(step) = path.next() else {
        return;
    };
    let last = path.clone().next().is_none();
    match (value, step) {
        (Value::Array(items), "*") => items
            .iter_mut()
            .for_each(|item| withhold(item, path.clone())),
        (Value::Object(fields), name) if last => {
            fields.remove(name);
        }
        (Value::Object(fields), name) => {
            if let Some(field) = fields.get_mut(name) {
                withhold(field, path);
            }
        }
        _ => {}
    }
}

/// Replaces each secret-named string anywhere in an answer with whether it is set. Numbers
/// and other values under such names, such as token counts, stay.
fn withhold_secrets(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                match field {
                    Value::String(text) if secret(name) => {
                        *field = json!({"present": !text.is_empty()});
                    }
                    field => withhold_secrets(field),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(withhold_secrets),
        _ => {}
    }
}

fn secret(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "password",
        "secret",
        "token",
        "usercode",
        "devicecode",
        "verificationcode",
        "authcode",
        "authorizationcode",
        "recoveryurl",
    ];
    const ENDINGS: &[&str] = &[
        "secret",
        "token",
        "password",
        "passphrase",
        "privatekey",
        "apikey",
        "authorization",
        "pem",
    ];
    let name: String = name
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .flat_map(char::to_lowercase)
        .collect();
    NAMES.contains(&name.as_str()) || ENDINGS.iter().any(|ending| name.ends_with(ending))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Path;

    /// A route that answers every request with 401, as an identity route does when the
    /// person's recent sign-in is missing.
    fn refusing_router() -> Router<AppState> {
        Router::new().route(
            "/api/v1/fixture/sign-in",
            axum::routing::get(|| async { StatusCode::UNAUTHORIZED })
                .post(|| async { StatusCode::UNAUTHORIZED }),
        )
    }

    const SIGN_IN_WRITES: &[Write] = &[Write {
        name: "save",
        router: refusing_router,
        method: Method::POST,
        path: "/api/v1/fixture/sign-in",
        send: Send::Fixed(None),
        offered: always,
        extra: Extra::NONE,
    }];

    /// A route's 401 means the person's recent sign-in: the read sends them to the page, the
    /// read of another part does too, and a change asks for that sign-in.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated schema"]
    async fn postgres_a_route_401_asks_for_the_persons_sign_in() -> anyhow::Result<()> {
        studio_db::test_util::isolated("settings_sign_in_401", |pool| async move {
            use crate::system_mcp::events::tests::{member, state_for};
            let state = state_for(pool.clone()).await?;
            let grant = member(&state, "Sign-in fixture").await?;
            let caller = Caller {
                authority: Authority::Agent(&grant),
                target: Target::Organization(grant.org_id),
            };
            let page = |router: fn() -> Router<AppState>,
                        read: &'static str,
                        also: &'static [Also]| Page {
                key: "fixture",
                scope: Scope::Organization,
                label: "Fixture",
                search_words: &[],
                who: Who::Anyone,
                router,
                read,
                fields: &[],
                also,
                writes: SIGN_IN_WRITES,
                withhold: &[],
                hidden: None,
                reach: Reach::Grant,
                link: Link::Page(SettingsPage::OrganizationPeople),
            };
            let own = read(
                &state,
                caller,
                &page(refusing_router, "/api/v1/fixture/sign-in", &[]),
            )
            .await?;
            assert_eq!(
                (&own["state"], &own["reason"]),
                (&json!("needs_person"), &json!(SIGN_IN)),
                "{own}"
            );
            const PART: &[Also] = &[Also {
                name: "part",
                loads: Loads::WithPage,
                router: refusing_router,
                read: "/api/v1/fixture/sign-in",
                fields: &[],
            }];
            fn answering() -> Router<AppState> {
                Router::new().route(
                    "/api/v1/fixture/page",
                    axum::routing::get(|| async { axum::Json(json!({})) }),
                )
            }
            let part = read(
                &state,
                caller,
                &page(answering, "/api/v1/fixture/page", PART),
            )
            .await?;
            assert_eq!(
                (&part["state"], &part["reason"]),
                (&json!("needs_person"), &json!(SIGN_IN)),
                "{part}"
            );
            let fixture = page(answering, "/api/v1/fixture/page", &[]);
            let changed = change(
                &state,
                caller,
                "fixture/save",
                &fixture,
                &SIGN_IN_WRITES[0],
                None,
            )
            .await;
            let changed = changed?;
            assert!(crate::settings::needs_sign_in(&changed), "{changed}");
            let gated = page(refusing_router, "/api/v1/fixture/sign-in", &[]);
            let changed = change(
                &state,
                caller,
                "fixture/save",
                &gated,
                &SIGN_IN_WRITES[0],
                None,
            )
            .await;
            let changed = changed?;
            assert!(
                crate::settings::needs_sign_in(&changed),
                "a page whose read needs the sign-in asks for it: {changed}"
            );
            Ok(())
        })
        .await
    }

    /// An import that brings nothing in is neither answered nor recorded as a change. One that
    /// conflicts brings the commits in on a branch of their own.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated schema"]
    async fn postgres_an_import_is_a_change_only_when_commits_came_in() -> anyhow::Result<()> {
        studio_db::test_util::isolated("settings_import_outcome", |pool| async move {
            use crate::system_mcp::events::tests::{member, state_for};
            fn importing() -> Router<AppState> {
                Router::new()
                    .route("/page", axum::routing::get(|| async { axum::Json(json!({})) }))
                    .route(
                        "/import/{outcome}",
                        axum::routing::post(|Path(outcome): Path<String>| async move {
                            axum::Json(json!({"import": {"outcome": outcome}}))
                        }),
                    )
            }
            let state = state_for(pool.clone()).await?;
            let grant = member(&state, "Import fixture").await?;
            let caller = Caller {
                authority: Authority::Agent(&grant),
                target: Target::Project(grant.project_id),
            };
            let source = find(caller, "source").expect("the Source page");
            let import = source.writes.iter().find(|write| write.name == "export-import");
            let page = Page {
                key: "source",
                scope: Scope::Project,
                label: "Project source",
                search_words: &[],
                who: Who::Anyone,
                router: importing,
                read: "/page",
                fields: &[],
                also: &[],
                writes: &[],
                withhold: &[],
                hidden: None,
                reach: Reach::Grant,
                link: Link::Project(ProjectSettingsPage::Source),
            };
            for (path, changed) in [
                ("/import/up_to_date", false),
                ("/import/conflict", true),
                ("/import/fast_forwarded", true),
                ("/import/merged", true),
            ] {
                let write = Write {
                    name: "export-import",
                    router: importing,
                    method: Method::POST,
                    path,
                    send: Send::Fixed(None),
                    offered: always,
                    extra: Extra {
                        changed: import.expect("its import").extra.changed,
                        ..Extra::NONE
                    },
                };
                let answer = send(&state, caller, "source/export-import", &page, &write, None).await?;
                let recorded: Value = sqlx::query_scalar("SELECT data->'succeeded' FROM audit_events WHERE action='agent.operation' ORDER BY id DESC LIMIT 1")
                    .fetch_one(&pool).await?;
                assert_eq!((&answer["changed"], &recorded), (&json!(changed), &json!(changed)), "{path}");
            }
            Ok(())
        })
        .await
    }

    #[test]
    fn secret_strings_become_presence_and_counts_stay() {
        let mut answer = json!({
            "token": "fixture-token", "tokens": 12, "clientSecret": "", "total": {"tokens": 3},
            "rows": [{"accessToken": "fixture", "name": "kept"}], "code": 7,
            "client_secret": "fixture", "api_key": "fixture", "user_code": "ABCD", "max_tokens": 9,
        });
        withhold_secrets(&mut answer);
        assert_eq!(
            answer,
            json!({
                "token": {"present": true}, "tokens": 12, "clientSecret": {"present": false},
                "total": {"tokens": 3}, "rows": [{"accessToken": {"present": true}, "name": "kept"}],
                "code": 7,
                "client_secret": {"present": true}, "api_key": {"present": true},
                "user_code": {"present": true}, "max_tokens": 9,
            })
        );
    }

    /// A status or error code passes through; sign-in codes, authorization values, passphrases
    /// and PEM keys don't.
    #[test]
    fn a_status_code_stays_and_sign_in_secrets_go() {
        let mut answer = json!({
            "error": {"code": "rate_limited", "message": "kept"}, "status": {"code": 2},
            "deviceCode": "fixture", "verification_code": "fixture", "authCode": "fixture",
            "Authorization": "Bearer fixture", "proxyAuthorization": "fixture",
            "passphrase": "fixture", "keyPassphrase": "fixture", "privateKeyPem": "fixture",
            "certificatePem": "",
        });
        withhold_secrets(&mut answer);
        assert_eq!(
            answer,
            json!({
                "error": {"code": "rate_limited", "message": "kept"}, "status": {"code": 2},
                "deviceCode": {"present": true}, "verification_code": {"present": true},
                "authCode": {"present": true}, "Authorization": {"present": true},
                "proxyAuthorization": {"present": true}, "passphrase": {"present": true},
                "keyPassphrase": {"present": true}, "privateKeyPem": {"present": true},
                "certificatePem": {"present": false},
            })
        );
    }

    /// A route's 404, 501 and 401 stay what they are instead of reading as the person's refusal
    /// or sign-in.
    #[test]
    fn a_route_refusal_keeps_its_kind() {
        let message = json!({"error": "The service isn't set up."});
        assert!(matches!(
            refusal(StatusCode::NOT_FOUND, &message),
            AppError::NotFound
        ));
        assert!(matches!(
            refusal(StatusCode::FORBIDDEN, &message),
            AppError::Forbidden
        ));
        assert!(matches!(
            refusal(StatusCode::NOT_IMPLEMENTED, &message),
            AppError::NotConfigured(text) if text == "The service isn't set up."
        ));
        assert!(matches!(
            refusal(StatusCode::UNAUTHORIZED, &Value::Null),
            AppError::Unauthorized
        ));
        assert!(matches!(
            refusal(
                StatusCode::FORBIDDEN,
                &json!({"code": "reauthentication_required"})
            ),
            AppError::ReauthenticationRequired
        ));
    }

    #[test]
    fn withheld_fields_leave_their_siblings() {
        let mut answer = json!({"preparations": [
            {"status": {"state": "failed", "logTail": "diagnostics"}},
            {"status": {"state": "ready"}},
        ], "status": {"error": "diagnostics", "phase": "checked"}});
        withhold(&mut answer, "preparations/*/status/logTail".split('/'));
        withhold(&mut answer, "status/error".split('/'));
        assert_eq!(
            answer,
            json!({"preparations": [
            {"status": {"state": "failed"}},
            {"status": {"state": "ready"}},
        ], "status": {"phase": "checked"}})
        );
    }

    /// A cache keeps what the page shows beside it, not its build's source files.
    #[test]
    fn a_dependency_cache_keeps_its_state_and_outcome() {
        let mut answer = json!({"available": true, "preparations": [{
            "repository": "acme/shop", "workspace": ".",
            "status": {"build": {"state": "failed", "files": ["a", "b"]}, "tenant": "t",
                "result": {"image": "base", "outcome": {"status": "unsupported", "reason": "no lock file", "code": "lock", "log": "x"}}},
        }, {"repository": "acme/shop", "status": null}]});
        dependencies_shown(&mut answer);
        assert_eq!(
            answer["preparations"],
            json!([{
                "repository": "acme/shop", "workspace": ".",
                "status": {"build": {"state": "failed"},
                    "result": {"outcome": {"status": "unsupported", "reason": "no lock file", "code": "lock"}}},
            }, {"repository": "acme/shop", "status": null}])
        );
    }

    #[test]
    fn a_form_must_name_one_of_its_fields() {
        let form = r#"{"connectionIds":"the list"}"#;
        assert!(names_a_field(form, r#"{"connectionIds":[]}"#));
        assert!(names_a_field(
            form,
            r#"{"connectionIds":[],"colour":"red"}"#
        ));
        for body in ["{}", r#"{"connectionId":null}"#, "[]"] {
            assert!(!names_a_field(form, body), "{body}");
        }
    }

    #[test]
    fn a_choice_puts_only_a_plain_id_in_the_path() {
        let only = r#"{"installation":"the id"}"#;
        assert_eq!(
            chosen_id(only, "installation", r#"{"installation":81}"#)
                .unwrap()
                .0,
            json!(81)
        );
        for body in [
            r#"{"installation":81,"account":"acme"}"#,
            "{}",
            "[81]",
            "81",
        ] {
            assert!(chosen_id(only, "installation", body).is_err(), "{body}");
        }
        let revised = r#"{"connection":"the id","revision":"the revision"}"#;
        let (chosen, rest) =
            chosen_id(revised, "connection", r#"{"connection":"a1","revision":3}"#).unwrap();
        assert_eq!(
            (chosen, Value::Object(rest)),
            (json!("a1"), json!({"revision": 3}))
        );
        assert!(chosen_id(revised, "connection", r#"{"revision":3}"#).is_err());
        assert!(
            chosen_id(
                revised,
                "connection",
                r#"{"connection":"a1","action":"revoke"}"#
            )
            .is_err()
        );
        assert_eq!(path_segment(&json!(81)).unwrap(), "81");
        assert_eq!(path_segment(&json!("a1-b2")).unwrap(), "a1-b2");
        for id in [
            json!("81/../82"),
            json!("81%2F"),
            json!(""),
            json!(null),
            json!([81]),
        ] {
            assert!(path_segment(&id).is_err(), "{id}");
        }
    }

    #[test]
    fn page_keys_and_changes_are_distinct() {
        let mut keys = std::collections::BTreeSet::new();
        for page in PAGES {
            assert!(
                keys.insert((page.scope.as_str(), page.key.to_owned())),
                "{}",
                page.key
            );
            for write in page.writes {
                assert!(
                    !write.name.contains('/'),
                    "{}/{} can't be found by its key",
                    page.key,
                    write.name
                );
                assert!(keys.insert((page.scope.as_str(), format!("{}/{}", page.key, write.name))));
                assert!(
                    write.extra.own.is_none()
                        || matches!(
                            write.send,
                            Send::Choice { .. }
                                | Send::Form { whole: true, .. }
                                | Send::Shown { .. }
                        ),
                    "{}/{} checks its person only on a choice, form or confirmed button",
                    page.key,
                    write.name
                );
                if let Send::Form { form, .. } | Send::Choice { form, .. } = write.send {
                    assert!(serde_json::from_str::<Value>(form).is_ok_and(|form| form.is_object()));
                }
                if let Send::Form { form, .. } | Send::Choice { form, .. } = write.send {
                    let form: Value = serde_json::from_str(form).unwrap();
                    for scope in ["org", "project"] {
                        assert!(
                            form.get(scope).is_none(),
                            "{}/{} takes {scope} from its form",
                            page.key,
                            write.name
                        );
                    }
                }
                if let Send::Choice { name, .. } = write.send {
                    assert!(
                        !matches!(name, "org" | "project"),
                        "{}/{} chooses {name}",
                        page.key,
                        write.name
                    );
                }
                if let Send::Form {
                    form, fixed, whole, ..
                } = write.send
                {
                    assert!(
                        whole || fixed.is_none(),
                        "{}/{} sends its form as is, so nothing fixed is laid over it",
                        page.key,
                        write.name
                    );
                    assert!(fixed.is_none_or(|fixed| {
                        serde_json::from_str::<Value>(fixed).is_ok_and(|fixed| fixed.is_object())
                    }));
                    let form: Value = serde_json::from_str(form).unwrap();
                    for name in path_names(write.path) {
                        assert!(
                            matches!(name, "org" | "project")
                                || (whole && form.get(name).is_some()),
                            "{}/{} fills {{{name}}} from no field",
                            page.key,
                            write.name
                        );
                    }
                }
            }
            assert!(page.read.starts_with("/api/v1/"));
        }
        for definition in crate::settings::definitions() {
            let scope = definition.scope.as_str();
            for (taken_scope, key) in &keys {
                assert!(
                    *taken_scope != scope
                        || (key != definition.key
                            && !key.starts_with(&format!("{}/", definition.key))
                            && !definition.key.starts_with(&format!("{key}/"))),
                    "{scope}/{key} collides with the setting {}",
                    definition.key
                );
            }
        }
    }
}
