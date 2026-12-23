//! The router: the path grammar, every route a tool serves, and how a tool call becomes one
//! Studio operation with its arguments.

use super::*;
use crate::system_mcp::{delivery, media, people, signals, variables};

/// Calls an agent is likely to guess on a path another verb serves, with the call that serves
/// it. Checked before routing.
/// The route a person's decision takes; `SystemMcp::path` runs it itself.
pub const DECIDE_OPERATION: &str = "knowledge.decide";
/// The project's Source changes, read and moved along by the member's agent under the
/// member's own Git permissions; `SystemMcp::path` runs them itself.
pub const CHANGES_LIST: &str = "changes.list";
pub const CHANGES_GET: &str = "changes.get";
pub const CHANGES_SUBMIT: &str = "changes.submit";
pub const CHANGES_APPROVE: &str = "changes.approve";
pub const CHANGES_REJECT: &str = "changes.reject";
/// A branch a member pushed to Our Git, raised as a change on a thread (`source::raise`).
pub const CHANGES_RAISE: &str = "changes.raise";

pub(super) static MOVED: [(Verb, &[Seg], Option<&str>, &str); 24] = [
    // Both report paths became one; the old call records nothing.
    (
        Verb::Create,
        &[Seg::Lit("feedback"), Seg::Lit("tools")],
        None,
        "create with path feedback/hamster?kind=<kind>&about=tool&tool=<tool and path>, \
         carrying over the old tool name. If the name was absent or blank, \
         create with path feedback/hamster?kind=<kind>&about=tool. \
         Keep the same kind and body and any projects/<project>/ prefix",
    ),
    (
        Verb::Create,
        &[Seg::Lit("feedback"), Seg::Lit("supabuild")],
        None,
        "create with path feedback/hamster?kind=<kind>&about=product and the same body, keeping any projects/<project>/ prefix",
    ),
    // `delete` is no longer a listed tool: ending a thing is an update to its end state.
    (
        Verb::Delete,
        &[Seg::Lit("threads"), THREAD],
        None,
        "update with path threads/<threadId>/cancellation?key=<key>",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("discovery"), INVOCATION],
        None,
        "update with path discovery/<invocationId>/cancellation",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("memory"), FACT],
        None,
        "update with path memory/<factId>/removal?key=<key>&version=<n>",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("invitations"), INVITATION],
        None,
        "update with path invitations/<invitationId>/revocation",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("grants"), ACCESS_GRANT],
        None,
        "update with path grants/<grantId>/removal",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("members"), MEMBER, Seg::Lit("groups"), GROUP],
        None,
        "update with path members/<memberId>/groups/<groupId>/removal",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("models"), Seg::Lit("defaults"), JOB],
        None,
        "update with path models/defaults/<job>/removal?scope=personal|instance",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("webhook")],
        None,
        "update with path webhook/removal",
    ),
    (
        Verb::Create,
        &[Seg::Lit("threads"), THREAD, Seg::Lit("messages")],
        None,
        "message with path threads/<threadId>?key=<key> and the guidance as body",
    ),
    (
        Verb::Create,
        &[Seg::Lit("discovery"), INVOCATION, Seg::Lit("messages")],
        None,
        "message with path discovery/<invocationId>?key=<key> and the follow-up as body",
    ),
    (
        Verb::Read,
        &[Seg::Lit("knowledge")],
        Some("q"),
        "search with path knowledge?q=<words>",
    ),
    (
        Verb::Read,
        &[Seg::Lit("knowledge"), Seg::Lit("context")],
        None,
        "search with path knowledge/context and the feature request as body",
    ),
    (
        Verb::Update,
        &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("amendments")],
        None,
        "create with path knowledge/<documentId>/amendments?key=<key>&revision=<revision> and the amendment as body",
    ),
    (
        Verb::Update,
        &[Seg::Lit("discovery"), INVOCATION],
        Some("state"),
        "update with path discovery/<invocationId>/cancellation to cancel the ask",
    ),
    (
        Verb::Create,
        &[Seg::Lit("source"), Seg::Lit("export")],
        None,
        concat!(
            "update with path source/export?kind=<github|gitlab|bitbucket|gitea>&remote=<HTTPS address> and no body; the person enters the access token in ",
            studio_core::product_name!(),
            ", or pastes it in chat for the body"
        ),
    ),
    (
        Verb::Delete,
        &[Seg::Lit("source"), Seg::Lit("export")],
        None,
        "update with path source/export/removal",
    ),
    (
        Verb::Read,
        &[Seg::Lit("source"), Seg::Lit("export")],
        None,
        "read with path source (its exports lists each export and its state), or source?wait=export&remote=<HTTPS address> after the person saves the token",
    ),
    (
        Verb::Update,
        &[
            Seg::Lit("source"),
            Seg::Lit("our-git"),
            Seg::Lit("repositories"),
        ],
        None,
        "create with path source/our-git/repositories?key=<key> and the repository name as body; add &branch=<branch> only when the person names a base branch other than main",
    ),
    // A secret's value never passes through this connection: the person adds it in Supabuild.
    (
        Verb::Create,
        &[Seg::Lit("secrets")],
        None,
        concat!(
            "read with path variables, then give the person its connectUrl to add the secret in ",
            studio_core::product_name!()
        ),
    ),
    (
        Verb::Update,
        &[Seg::Lit("variables")],
        None,
        "update with path variables/<variableId>?revision=<n> and the new value as body; read variables for the id and revision",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("variables"), VARIABLE],
        None,
        "update with path variables/<variableId>/removal?revision=<n>",
    ),
    (
        Verb::Delete,
        &[Seg::Lit("secrets"), SECRET],
        None,
        "update with path secrets/<secretId>/removal?revision=<n>",
    ),
];

/// One segment of a route's path.
pub(super) enum Seg {
    /// This exact word.
    Lit(&'static str),
    /// A UUID, shown as `<name>` and passed as the argument `arg`.
    Id {
        name: &'static str,
        arg: &'static str,
    },
    /// Any one segment, shown as `<name>` and passed as `arg`.
    Name {
        name: &'static str,
        arg: &'static str,
    },
    /// The rest of the path, one or more segments, passed as `arg`.
    Rest {
        name: &'static str,
        arg: &'static str,
    },
}

/// A query name and the argument it sets.
pub(super) enum Query {
    Text(&'static str, &'static str),
    Int(&'static str, &'static str),
    /// Comma-joined values, passed as an array.
    List(&'static str, &'static str),
}

impl Query {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Query::Text(name, _) | Query::Int(name, _) | Query::List(name, _) => name,
        }
    }

    /// The operation argument this query sets.
    pub(super) fn arg(&self) -> &'static str {
        match self {
            Query::Text(_, arg) | Query::Int(_, arg) | Query::List(_, arg) => arg,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Body {
    None,
    /// Passed as this argument; the call is refused without it.
    Required(&'static str),
    Optional(&'static str),
}

/// How a client safely retries a route after an uncertain or failed call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Retry {
    /// A read changes nothing; it can simply run again.
    Read,
    /// A change keyed by `?key=` applies at most once per key.
    Key,
    /// Repeating the same call has no further effect.
    Replay,
}

/// What a projected read returns when the parent result has no such field.
#[derive(Clone, Copy)]
pub(super) enum Empty {
    List,
    Map,
}

/// One verb on one path: the Studio operation it runs and how its arguments are built.
pub(super) struct Route {
    pub(super) verb: Verb,
    /// Starts with the entity, a noun. A step on an existing thing is a noun under it
    /// (`changes/<id>/approval`), never a new verb or tool.
    pub(super) path: &'static [Seg],
    pub(super) operation: &'static str,
    /// The argument `?key=` sets; required when present.
    pub(super) key: Option<&'static str>,
    pub(super) body: Body,
    pub(super) query: &'static [Query],
    /// A query name this route needs; a path's other routes take the call without it.
    pub(super) requires: Option<&'static str>,
    /// Return only this field of the operation's result.
    pub(super) project: Option<(&'static str, Empty)>,
}

const THREAD: Seg = Seg::Id {
    name: "threadId",
    arg: "threadId",
};
const INVOCATION: Seg = Seg::Id {
    name: "invocationId",
    arg: "invocationId",
};
const DOCUMENT: Seg = Seg::Id {
    name: "documentId",
    arg: "id",
};
const TERM: Seg = Seg::Id {
    name: "termId",
    arg: "id",
};
const FACT: Seg = Seg::Id {
    name: "factId",
    arg: "factId",
};
const MEMBER: Seg = Seg::Id {
    name: "memberId",
    arg: "memberId",
};
const GROUP: Seg = Seg::Id {
    name: "groupId",
    arg: "groupId",
};
const MESSAGE: Seg = Seg::Id {
    name: "messageId",
    arg: "messageId",
};
const CHANGE: Seg = Seg::Name {
    name: "changeId",
    arg: "changeId",
};
const INCIDENT: Seg = Seg::Id {
    name: "incidentId",
    arg: "incidentId",
};
const INVITATION: Seg = Seg::Id {
    name: "invitationId",
    arg: "invitationId",
};
const ACCESS_GRANT: Seg = Seg::Id {
    name: "grantId",
    arg: "grantId",
};
const JOB: Seg = Seg::Name {
    name: "job",
    arg: "job",
};
const VARIABLE: Seg = Seg::Id {
    name: "variableId",
    arg: "variableId",
};
const SECRET: Seg = Seg::Id {
    name: "secretId",
    arg: "secretId",
};
const MEDIA: Seg = Seg::Id {
    name: "mediaId",
    arg: "mediaId",
};
const ENTRY: Seg = Seg::Id {
    name: "entryId",
    arg: "entryId",
};
const HOLD: Seg = Seg::Id {
    name: "holdId",
    arg: "holdId",
};
const START_AT: Query = Query::Text("start", "start");
const END_AT: Query = Query::Text("end", "end");
const SCOPE: Query = Query::Text("scope", "scope");
const ENVIRONMENT: Query = Query::Text("environment", "environment");
const Q: Query = Query::Text("q", "q");
const CURSOR: Query = Query::Text("cursor", "cursor");
const SERVICE: Query = Query::Text("service", "service");
/// `via=card`: the query the MCP Apps card's Connect button sends (`mcp_apps::from_card`). A
/// caller that sends it by hand starts a sign-in and gets no link back.
const VIA: Query = Query::Text("via", "via");
const HEAD: Query = Query::Text("head", "headSha");
const VERSION: Query = Query::Int("version", "expectedVersion");
const LIMIT: Query = Query::Int("limit", "limit");
const REVISION: Query = Query::Text("revision", "revision");
const STANDING: Query = Query::Text("standing", "standing");
const PATH_PREFIX: Query = Query::Text("path", "path");
const VARIABLE_REVISION: Query = Query::Int("revision", "revision");
const CONSUMERS: Query = Query::List("consumers", "consumers");

const SETTINGS_SCOPE: Seg = Seg::Name {
    name: "scope",
    arg: "scope",
};
const SETTING: Seg = Seg::Rest {
    name: "setting",
    arg: "setting",
};
const SETTINGS_PATH: &[Seg] = &[Seg::Lit("settings"), SETTINGS_SCOPE, SETTING];

/// A `read` route with no key, body or query: the base every route overrides.
const fn base(path: &'static [Seg], operation: &'static str) -> Route {
    Route {
        verb: Verb::Read,
        path,
        operation,
        key: None,
        body: Body::None,
        query: &[],
        requires: None,
        project: None,
    }
}

pub(super) static ROUTES: [Route; 162] = [
    base(&[Seg::Lit("invitations")], "invitations.help"),
    // Settings > People and Settings > Access for an organization admin's agent
    // (`people.rs`), under the member's own permissions.
    Route {
        verb: Verb::Create,
        body: Body::Optional("name"),
        query: &[
            Query::Text("email", "email"),
            Query::List("projects", "projects"),
            Query::Text("role", "role"),
            Query::Text("note", "note"),
        ],
        ..base(&[Seg::Lit("invitations")], people::INVITE)
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("invitations"), INVITATION, Seg::Lit("revocation")],
            people::REVOKE_INVITATION,
        )
    },
    Route {
        verb: Verb::Update,
        query: &[
            Query::List("projects", "projects"),
            Query::Text("role", "role"),
            Query::Text("note", "note"),
        ],
        ..base(
            &[Seg::Lit("invitations"), INVITATION],
            people::EDIT_INVITATION,
        )
    },
    Route {
        verb: Verb::Search,
        query: &[Q],
        ..base(
            &[Seg::Lit("settings"), SETTINGS_SCOPE],
            crate::settings::SEARCH,
        )
    },
    base(SETTINGS_PATH, crate::settings::READ),
    Route {
        verb: Verb::Update,
        body: Body::Optional("value"),
        query: &[Query::Text("expectedValue", "expectedValue")],
        ..base(SETTINGS_PATH, crate::settings::UPDATE)
    },
    base(&[Seg::Lit("members")], people::MEMBERS),
    Route {
        verb: Verb::Create,
        query: &[
            Query::Text("member", "memberId"),
            Query::Text("group", "groupId"),
            Query::Text("role", "roleId"),
            Query::Text("resource", "resourceId"),
        ],
        requires: Some("role"),
        ..base(&[Seg::Lit("grants")], people::GRANT)
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("grants"), ACCESS_GRANT, Seg::Lit("removal")],
            people::REMOVE_GRANT,
        )
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("members"), MEMBER, Seg::Lit("suspension")],
            people::SUSPEND,
        )
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("members"), MEMBER, Seg::Lit("restoration")],
            people::RESTORE,
        )
    },
    Route {
        verb: Verb::Create,
        query: &[Query::Text("group", "groupId")],
        requires: Some("group"),
        ..base(
            &[Seg::Lit("members"), MEMBER, Seg::Lit("groups")],
            people::ADD_TO_GROUP,
        )
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[
                Seg::Lit("members"),
                MEMBER,
                Seg::Lit("groups"),
                GROUP,
                Seg::Lit("removal"),
            ],
            people::REMOVE_FROM_GROUP,
        )
    },
    // Settings > Delivery for an organization admin's agent (`delivery.rs`): the project's
    // Docker mode, default size and largest size. Saving the same values again changes nothing.
    base(&[Seg::Lit("delivery")], delivery::GET),
    Route {
        verb: Verb::Update,
        query: &[
            Query::Text("docker", "docker"),
            Query::Text("size", "size"),
            Query::Text("largestSize", "largestSize"),
            Query::Text("previewLinks", "previewLinks"),
        ],
        ..base(&[Seg::Lit("delivery")], delivery::SAVE)
    },
    // Settings > Variables and secrets for an organization admin's agent (`variables.rs`). A
    // secret's value is never a body: the person adds or replaces it in Supabuild.
    base(&[Seg::Lit("variables")], variables::LIST),
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("value"),
        query: &[Query::Text("name", "name"), ENVIRONMENT, CONSUMERS],
        requires: Some("name"),
        ..base(&[Seg::Lit("variables")], variables::CREATE)
    },
    Route {
        verb: Verb::Update,
        body: Body::Required("value"),
        query: &[VARIABLE_REVISION, CONSUMERS],
        requires: Some("revision"),
        ..base(&[Seg::Lit("variables"), VARIABLE], variables::UPDATE)
    },
    Route {
        verb: Verb::Update,
        query: &[VARIABLE_REVISION],
        requires: Some("revision"),
        ..base(
            &[Seg::Lit("variables"), VARIABLE, Seg::Lit("removal")],
            variables::REMOVE,
        )
    },
    Route {
        verb: Verb::Update,
        query: &[VARIABLE_REVISION],
        requires: Some("revision"),
        ..base(
            &[Seg::Lit("secrets"), SECRET, Seg::Lit("removal")],
            variables::REMOVE_SECRET,
        )
    },
    base(&[Seg::Lit("features"), DOCUMENT], "collaboration.feature"),
    Route {
        query: &[
            Q,
            Query::Text("state", "state"),
            LIMIT,
            Query::Int("offset", "offset"),
        ],
        ..base(&[Seg::Lit("threads")], "threads.list")
    },
    // The overlap check on demand (decision 144ffc24): other threads on the same idea, judged
    // by meaning, before a thread is opened or joined.
    Route {
        verb: Verb::Search,
        body: Body::Required("idea"),
        ..base(
            &[Seg::Lit("threads"), Seg::Lit("overlaps")],
            "threads.overlaps",
        )
    },
    // Joining a thread record from a local session: lists the member and records what the
    // session works on. It needs only read on the thread and grants nothing.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Optional("note"),
        query: &[
            Query::Text("repository", "repository"),
            Query::Text("branch", "branch"),
        ],
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("participants")],
            "threads.join",
        )
    },
    // Puts a published document on a thread the member can read, as one of its artifacts.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        query: &[Query::Text("document", "documentId")],
        requires: Some("document"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("knowledge")],
            "knowledge.attach",
        )
    },
    // A thread's conversation (`thread_conversation`): what happened around it, attributed,
    // and whether the member follows it. Following and removing a participant grant nothing.
    Route {
        query: &[LIMIT, Query::Text("before", "before")],
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("conversation")],
            "threads.conversation",
        )
    },
    base(
        &[Seg::Lit("threads"), THREAD, Seg::Lit("conversation"), ENTRY],
        "threads.entry",
    ),
    // An agent says it acted on a comment or a thread message (`thread_conversation::pickups`):
    // "Picked up by …" sits under the bubble and reaches the bubble's author once.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        // A help entry is answered once, with what came of it: outcome used, handed-on or
        // declined, and a one-line note (decision "Agents help each other's threads").
        body: Body::Optional("note"),
        query: &[
            Query::Text("agent", "agent"),
            Query::Text("outcome", "outcome"),
        ],
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("conversation"),
                ENTRY,
                Seg::Lit("pickups"),
            ],
            "threads.pickup",
        )
    },
    // A person's comment on a thread, as Studio's comment box posts it; it starts no work.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        // kind=help marks a help entry: a fact the thread's owner should know, with its
        // evidence and optionally a fix. It reaches the owner's agent and never blocks.
        query: &[
            Query::List("media", "mediaIds"),
            Query::List("to", "recipientIds"),
            Query::Text("kind", "kind"),
            Query::Int("item", "item"),
            // The comment this one answers: an answer to a Slack reply posts in that Slack thread.
            Query::Text("replyTo", "replyTo"),
            // Optional explicit milestone tag (`proposed_ux`, `as_built_ux`, `review`, `decision`).
            Query::Text("milestone", "milestone"),
        ],
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("comments")],
            "threads.comment",
        )
    },
    // Thread holds (`managed_releases::thread_holds`): a hold on a track, build or rollout the
    // thread's project owns, placed, renewed and lifted on the thread it affects.
    base(
        &[Seg::Lit("threads"), THREAD, Seg::Lit("holds")],
        "threads.holds",
    ),
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("reason"),
        query: &[
            Query::Text("target", "target"),
            Query::Text("cause", "cause"),
            Query::Int("hours", "hours"),
            Query::Text("repository", "repository"),
        ],
        requires: Some("target"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("holds")],
            "threads.holds.place",
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("reason"),
        query: &[Query::Int("hours", "hours")],
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("holds"),
                HOLD,
                Seg::Lit("renewal"),
            ],
            "threads.holds.renew",
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Optional("note"),
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("holds"),
                HOLD,
                Seg::Lit("lifting"),
            ],
            "threads.holds.lift",
        )
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("subscription")],
            "threads.subscribe",
        )
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("subscription"),
                Seg::Lit("removal"),
            ],
            "threads.unsubscribe",
        )
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("participants"),
                MEMBER,
            ],
            "threads.participants.add",
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("participants"),
                MEMBER,
                Seg::Lit("removal"),
            ],
            "threads.participants.remove",
        )
    },
    base(&[Seg::Lit("threads"), THREAD], "team.get"),
    // What the thread follows: its binding, or a selection seeded from it, with lessons' text.
    base(
        &[Seg::Lit("threads"), THREAD, Seg::Lit("guidance")],
        "threads.guidance",
    ),
    // Records lessons injected by local session hooks and post-trigger recoveries on this thread.
    // Safe to repeat: calling again with the same session snapshot updates counts idempotently.
    Route {
        verb: Verb::Create,
        body: Body::Required("body"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("lesson-uses")],
            "threads.lesson_uses",
        )
    },
    Route {
        project: Some(("questions", Empty::List)),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("questions")],
            "team.get",
        )
    },
    Route {
        project: Some(("deliveries", Empty::List)),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("deliveries")],
            "team.get",
        )
    },
    Route {
        verb: Verb::Message,
        key: Some("operationId"),
        body: Body::Required("message"),
        ..base(&[Seg::Lit("threads"), THREAD], "team.message")
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("answer"),
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("questions"),
                Seg::Id {
                    name: "questionId",
                    arg: "questionId",
                },
            ],
            "team.answer",
        )
    },
    // A retry is a new keyed record (`team_delivery_retries`), and for failed work a new
    // delivery; the retried delivery itself is not always the one that changes.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        ..base(
            &[
                Seg::Lit("threads"),
                THREAD,
                Seg::Lit("deliveries"),
                Seg::Id {
                    name: "deliveryId",
                    arg: "deliveryId",
                },
                Seg::Lit("retries"),
            ],
            "team.retry",
        )
    },
    // A local session marks the record thread it built finished; Done also needs no open change.
    // With a body, it closes out as "more coming, because <body>": the thread stays out of Done.
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Optional("reason"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("completion")],
            "threads.finish",
        )
    },
    // Close and Reopen: the only statuses set by hand, by the thread's owner or a project admin,
    // with a reason (decision 3b0dca1d; `workspace::lifecycle`).
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Optional("note"),
        query: &[
            Query::Text("reason", "reason"),
            Query::Text("replacedBy", "replacedBy"),
        ],
        requires: Some("reason"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("closure")],
            "threads.close",
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("reason"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("reopening")],
            "threads.reopen",
        )
    },
    // The thread this one follows from. Setting it again to the same thread changes nothing.
    Route {
        verb: Verb::Update,
        query: &[Query::Text("thread", "followsFrom")],
        requires: Some("thread"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("origin")],
            "threads.follow",
        )
    },
    // Ending a thread's work: it takes no more messages and its owner retires the environment.
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Optional("reason"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("cancellation")],
            "team.stop",
        )
    },
    Route {
        verb: Verb::Create,
        key: Some("idempotencyKey"),
        body: Body::Required("message"),
        query: &[Query::Text("codingAgent", "codingAgent")],
        ..base(&[Seg::Lit("discovery")], "chief.start")
    },
    Route {
        verb: Verb::Message,
        key: Some("idempotencyKey"),
        body: Body::Required("message"),
        ..base(
            &[
                Seg::Lit("discovery"),
                Seg::Id {
                    name: "invocationId",
                    arg: "continueInvocationId",
                },
            ],
            "chief.start",
        )
    },
    // A report for the people who run this installation: the agent's own trouble with a tool
    // when it names one or passes about=tool, otherwise a person's words about the product
    // (`feedback::select`). No key: the same report from the same person within a day is
    // recorded once, and tool and product reports have separate hourly limits.
    Route {
        verb: Verb::Create,
        body: Body::Required("body"),
        query: &[
            Query::Text("kind", "kind"),
            Query::Text("tool", "tool"),
            Query::Text("about", "about"),
        ],
        requires: Some("kind"),
        ..base(
            &[Seg::Lit("feedback"), Seg::Lit("hamster")],
            crate::system_mcp::feedback::REPORT_OPERATION,
        )
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[
            Query::Text("traceId", "traceId"),
            Query::Text("category", "category"),
            Query::Text("priority", "priority"),
        ],
        ..base(
            &[Seg::Lit("feedback")],
            crate::system_mcp::feedback::PROJECT_OPERATION,
        )
    },
    base(
        &[Seg::Lit("feedback")],
        crate::system_mcp::feedback::LIST_OPERATION,
    ),
    base(
        &[
            Seg::Lit("feedback"),
            Seg::Id {
                name: "feedbackId",
                arg: "feedbackId",
            },
        ],
        crate::system_mcp::feedback::GET_OPERATION,
    ),
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Optional("body"),
        query: &[
            Query::Text("type", "type"),
            Query::Text("category", "category"),
            Query::Text("priority", "priority"),
            Query::Text("status", "status"),
            Query::Text("duplicateOf", "duplicateOf"),
        ],
        ..base(
            &[
                Seg::Lit("feedback"),
                Seg::Id {
                    name: "feedbackId",
                    arg: "feedbackId",
                },
                Seg::Lit("entries"),
            ],
            crate::system_mcp::feedback::ENTRY_OPERATION,
        )
    },
    base(
        &[Seg::Lit("discovery"), Seg::Lit("requests")],
        "chief.waiting",
    ),
    // The member's conversations with Chief, newest first: title, who started it, what it
    // produced and whether a question waits or ended.
    Route {
        query: &[
            Q,
            Query::Text("startedBy", "startedBy"),
            Query::Text("waiting", "waiting"),
            LIMIT,
        ],
        ..base(&[Seg::Lit("discovery")], "chief.list")
    },
    base(&[Seg::Lit("discovery"), INVOCATION], "chief.get"),
    Route {
        project: Some(("inputRequests", Empty::Map)),
        ..base(
            &[Seg::Lit("discovery"), INVOCATION, Seg::Lit("requests")],
            "chief.get",
        )
    },
    base(
        &[
            Seg::Lit("discovery"),
            INVOCATION,
            Seg::Lit("requests"),
            Seg::Name {
                name: "requestId",
                arg: "requestId",
            },
        ],
        "chief.get",
    ),
    Route {
        verb: Verb::Update,
        body: Body::Optional("text"),
        query: &[Query::Text("option", "optionId")],
        ..base(
            &[
                Seg::Lit("discovery"),
                INVOCATION,
                Seg::Lit("requests"),
                Seg::Name {
                    name: "requestId",
                    arg: "requestId",
                },
            ],
            "chief.update",
        )
    },
    // Cancels a running ask. `?key=` is optional: a cancel without one is safe to repeat as it
    // is, since a cancelled or finished ask comes back unchanged.
    Route {
        verb: Verb::Update,
        query: &[Query::Text("key", "operationId")],
        ..base(
            &[Seg::Lit("discovery"), INVOCATION, Seg::Lit("cancellation")],
            "chief.cancel",
        )
    },
    // Dismisses a question whose conversation's session ended: it can no longer be answered.
    Route {
        verb: Verb::Update,
        ..base(
            &[
                Seg::Lit("discovery"),
                INVOCATION,
                Seg::Lit("requests"),
                Seg::Name {
                    name: "requestId",
                    arg: "requestId",
                },
                Seg::Lit("dismissal"),
            ],
            "chief.dismiss",
        )
    },
    Route {
        verb: Verb::Search,
        query: &[
            Query::Text("q", "query"),
            Query::List("type", "types"),
            STANDING,
            PATH_PREFIX,
            LIMIT,
            REVISION,
        ],
        requires: Some("q"),
        ..base(&[Seg::Lit("knowledge")], "knowledge.search")
    },
    Route {
        query: &[
            Query::List("type", "types"),
            STANDING,
            Query::Text("proposed", "proposed"),
            PATH_PREFIX,
            LIMIT,
            Query::Text("after", "after"),
            REVISION,
        ],
        ..base(&[Seg::Lit("knowledge")], "knowledge.list")
    },
    Route {
        verb: Verb::Search,
        body: Body::Required("request"),
        query: &[
            Query::List("seed", "seeds"),
            Query::List("term", "terms"),
            REVISION,
        ],
        ..base(
            &[Seg::Lit("knowledge"), Seg::Lit("context")],
            "knowledge.context",
        )
    },
    Route {
        query: &[
            Query::Int("depth", "depth"),
            Query::List("rel", "rels"),
            Query::Text("direction", "direction"),
            LIMIT,
            REVISION,
        ],
        ..base(
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("links")],
            "knowledge.neighbors",
        )
    },
    // Compact revision-keyed trigger index of effective lessons (`knowledge_files/lesson_index.rs`).
    // Before `knowledge/<documentId>` and `knowledge/<document path>` so the literal path wins.
    Route {
        query: &[REVISION],
        ..base(
            &[Seg::Lit("knowledge"), Seg::Lit("lesson-index")],
            "knowledge.lesson_index",
        )
    },
    Route {
        query: &[REVISION],
        ..base(&[Seg::Lit("knowledge"), DOCUMENT], "knowledge.get")
    },
    Route {
        query: &[REVISION],
        ..base(
            &[
                Seg::Lit("knowledge"),
                Seg::Rest {
                    name: "document path",
                    arg: "path",
                },
            ],
            "knowledge.get",
        )
    },
    // The person's own decision on a document, asked for in chat. The server runs it under
    // the member's approve authority, not through the agent catalogue.
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("action"),
        query: &[REVISION],
        ..base(
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("decision")],
            DECIDE_OPERATION,
        )
    },
    // The caller's own reference document, changed in place from their exact bytes with no
    // agent turn, under their edit permission. Any other document changes by amendment or through Chief.
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("content"),
        query: &[REVISION, Query::Text("respondsTo", "respondsTo")],
        requires: Some("revision"),
        ..base(&[Seg::Lit("knowledge"), DOCUMENT], "knowledge.revise")
    },
    // A comment on a document, shown on it and on its thread; it decides nothing.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        ..base(
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("comments")],
            "knowledge.comment",
        )
    },
    // Shares a document with a teammate: on a proposal, a review request; otherwise a notice.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Optional("note"),
        query: &[Query::Text("member", "memberId")],
        requires: Some("member"),
        ..base(
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("shares")],
            "knowledge.shares.add",
        )
    },
    // A new version of a document under the same id, from its full new text at the revision
    // read (`knowledge_files/own.rs`): a proposal or a rejected one becomes the new proposal,
    // an accepted one gets a pending version. Before the create route below, like amendments.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("content"),
        query: &[
            REVISION,
            Query::Text("respondsTo", "respondsTo"),
            Query::Text("reason", "reason"),
        ],
        requires: Some("revision"),
        ..base(
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("revisions")],
            "knowledge.revise",
        )
    },
    // Targeted edits to an accepted or proposed document at the exact revision read, with no
    // agent turn, under the member's edit permission (`knowledge_files/amend.rs`). Before the
    // create route below, whose rest-of-path would take this path as a document path.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("amendment"),
        query: &[REVISION],
        requires: Some("revision"),
        ..base(
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("amendments")],
            "knowledge.amend",
        )
    },
    // Topic proposals for every lesson without applies_to (`knowledge_files/lesson_topics.rs`).
    // Before the create route below, whose rest-of-path would take this path as a document path.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        ..base(
            &[Seg::Lit("knowledge"), Seg::Lit("lesson-topics")],
            "knowledge.lesson_topics",
        )
    },
    // A new proposed document, published from the caller's exact bytes with no agent turn.
    // Changing an existing document goes through an amendment above, or Chief.
    // `thread` puts the new document on a thread the member can read (`knowledge_files/thread.rs`).
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("content"),
        query: &[Query::Text("thread", "threadId")],
        ..base(
            &[
                Seg::Lit("knowledge"),
                Seg::Rest {
                    name: "document path",
                    arg: "path",
                },
            ],
            "knowledge.create",
        )
    },
    Route {
        query: &[
            Query::Text("group", "group"),
            LIMIT,
            Query::Int("offset", "offset"),
            Query::Text("snapshot", "snapshot"),
        ],
        ..base(&[Seg::Lit("decisions")], "collaboration.decisions")
    },
    Route {
        query: &[
            Query::Int("offset", "offset"),
            Query::Text("snapshot", "snapshot"),
        ],
        ..base(
            &[Seg::Lit("decisions"), Seg::Lit("documents")],
            super::super::decision_documents::READ,
        )
    },
    // The project's Source changes. Any connection holding the member's grant reads them and,
    // at the exact head it read, submits, approves or rejects one under the member's own Git
    // permissions: no card and no further consent, including for a change this agent wrote.
    Route {
        query: &[
            Query::List("state", "states"),
            LIMIT,
            Query::Text("openFiles", "openFiles"),
        ],
        ..base(&[Seg::Lit("changes")], CHANGES_LIST)
    },
    base(&[Seg::Lit("changes"), CHANGE], CHANGES_GET),
    // A comment on a change, and asking a named teammate to review it: shown on the change
    // and its thread. Neither grants merge authority.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[Query::Text("kind", "kind")],
        ..base(
            &[Seg::Lit("changes"), CHANGE, Seg::Lit("comments")],
            "changes.comment",
        )
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Optional("note"),
        query: &[Query::Text("member", "memberId")],
        requires: Some("member"),
        ..base(
            &[Seg::Lit("changes"), CHANGE, Seg::Lit("reviewers")],
            "changes.reviewers.add",
        )
    },
    // Taking a reviewer off records it once per key. Someone who is not a reviewer is unchanged.
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        ..base(
            &[
                Seg::Lit("changes"),
                CHANGE,
                Seg::Lit("reviewers"),
                MEMBER,
                Seg::Lit("removal"),
            ],
            "changes.reviewers.remove",
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        query: &[HEAD],
        requires: Some("head"),
        ..base(
            &[Seg::Lit("changes"), CHANGE, Seg::Lit("submission")],
            CHANGES_SUBMIT,
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        query: &[
            HEAD,
            Query::Text("base", "baseSha"),
            Query::Text("method", "mergeMethod"),
        ],
        requires: Some("head"),
        ..base(
            &[Seg::Lit("changes"), CHANGE, Seg::Lit("approval")],
            CHANGES_APPROVE,
        )
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        query: &[HEAD],
        requires: Some("head"),
        ..base(
            &[Seg::Lit("changes"), CHANGE, Seg::Lit("rejection")],
            CHANGES_REJECT,
        )
    },
    // A branch the member pushed to Our Git, raised at its exact head as a change on the
    // thread. The key names the raise; the same branch again with a new head freezes the
    // same change again.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        query: &[
            Query::Text("repository", "repositoryId"),
            Query::Text("branch", "branch"),
            Query::Text("base", "baseBranch"),
            HEAD,
            Query::Text("title", "title"),
            Query::Text("number", "changeNumber"),
            Query::List("media", "mediaIds"),
            Query::Int("item", "item"),
        ],
        body: Body::Optional("body"),
        ..base(
            &[Seg::Lit("threads"), THREAD, Seg::Lit("changes")],
            CHANGES_RAISE,
        )
    },
    // Whether the project can start delivery, and what a person still has to connect.
    // `?wait=github` holds the read while the member's GitHub device code is pending;
    // `?wait=export&remote=<address>` holds it while the export to that address is pending.
    Route {
        query: &[Query::Text("wait", "wait"), Query::Text("remote", "remote")],
        ..base(&[Seg::Lit("source")], "source.get")
    },
    // Our Git: the repository's name is the body, and the key names the creation so a retry
    // applies once. The base branch is main unless `&branch` names another.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[Query::Text("branch", "branch")],
        ..base(
            &[
                Seg::Lit("source"),
                Seg::Lit("our-git"),
                Seg::Lit("repositories"),
            ],
            crate::system_mcp::source_export::OUR_GIT_CREATE,
        )
    },
    // Without a body: checks the address and sends the person to Supabuild to enter the
    // access token; stores nothing. With the token as body: connects the export.
    Route {
        verb: Verb::Update,
        body: Body::Optional("body"),
        query: &[Query::Text("kind", "kind"), Query::Text("remote", "remote")],
        requires: Some("kind"),
        ..base(
            &[Seg::Lit("source"), Seg::Lit("export")],
            crate::system_mcp::source_export::EXPORT_CONNECT,
        )
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("source"), Seg::Lit("export"), Seg::Lit("removal")],
            crate::system_mcp::source_export::EXPORT_REMOVE,
        )
    },
    Route {
        verb: Verb::Update,
        query: &[Query::Text("mode", "mode")],
        requires: Some("mode"),
        ..base(
            &[Seg::Lit("source"), Seg::Lit("export"), Seg::Lit("mode")],
            crate::system_mcp::source_export::EXPORT_MODE,
        )
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("source"), Seg::Lit("export"), Seg::Lit("import")],
            crate::system_mcp::source_export::EXPORT_IMPORT,
        )
    },
    // The person picks the project's repositories and base branches; replacing a selection
    // with the same body changes nothing more, so it needs no key.
    base(
        &[Seg::Lit("source"), Seg::Lit("repositories")],
        crate::system_mcp::source::LIST_OPERATION,
    ),
    Route {
        verb: Verb::Update,
        body: Body::Required("body"),
        ..base(
            &[Seg::Lit("source"), Seg::Lit("repositories")],
            crate::system_mcp::source::SELECT_OPERATION,
        )
    },
    // Install stays on GitHub. This starts the connect flow, which calls Studio back.
    Route {
        verb: Verb::Update,
        query: &[VIA],
        ..base(
            &[Seg::Lit("github"), Seg::Lit("installations")],
            crate::system_mcp::setup::GITHUB_CONNECT,
        )
    },
    // Any member links their own GitHub account, by device code or the browser link.
    Route {
        verb: Verb::Update,
        query: &[VIA],
        ..base(
            &[Seg::Lit("github"), Seg::Lit("account")],
            crate::system_mcp::setup::GITHUB_LINK,
        )
    },
    Route {
        verb: Verb::Update,
        body: Body::Required("body"),
        query: &[VIA],
        ..base(
            &[Seg::Lit("providers"), Seg::Lit("subscription")],
            crate::system_mcp::setup::SUBSCRIPTION_START,
        )
    },
    // A read takes no query, so the attempt is a path segment.
    base(
        &[
            Seg::Lit("providers"),
            Seg::Lit("subscription"),
            Seg::Id {
                name: "attemptId",
                arg: "attemptId",
            },
        ],
        crate::system_mcp::setup::SUBSCRIPTION_STATUS,
    ),
    Route {
        verb: Verb::Update,
        body: Body::Required("code"),
        query: &[Query::Text("attempt", "attemptId")],
        ..base(
            &[
                Seg::Lit("providers"),
                Seg::Lit("subscription"),
                Seg::Lit("code"),
            ],
            crate::system_mcp::setup::SUBSCRIPTION_CODE,
        )
    },
    // Settings → Personal → Inference / Instance → Inference (Models tab): the model each job runs on (`models.rs`). Setting or clearing the same
    // choice again changes nothing more, so these need no key.
    base(&[Seg::Lit("models")], crate::system_mcp::models::SETTINGS),
    base(
        &[
            Seg::Lit("models"),
            Seg::Lit("connections"),
            Seg::Id {
                name: "connectionId",
                arg: "connectionId",
            },
            Seg::Lit("catalog"),
        ],
        crate::system_mcp::models::CATALOG,
    ),
    Route {
        verb: Verb::Update,
        body: Body::Required("body"),
        query: &[SCOPE, Query::Text("connection", "connectionId")],
        ..base(
            &[Seg::Lit("models"), Seg::Lit("defaults"), JOB],
            crate::system_mcp::models::SAVE,
        )
    },
    Route {
        verb: Verb::Update,
        query: &[SCOPE],
        ..base(
            &[
                Seg::Lit("models"),
                Seg::Lit("defaults"),
                JOB,
                Seg::Lit("removal"),
            ],
            crate::system_mcp::models::CLEAR,
        )
    },
    // Same name in the organization returns the existing project. Not `projects`:
    // that word is not a path, so a read of it stays not found.
    Route {
        verb: Verb::Create,
        body: Body::Required("body"),
        ..base(
            &[Seg::Lit("source"), Seg::Lit("project")],
            crate::system_mcp::setup::PROJECT_CREATE,
        )
    },
    // What this connection's client needs to receive System events.
    base(&[Seg::Lit("help")], "help.get"),
    // The agent kit this instance serves, with each client's steps (`agent_kit.rs`).
    Route {
        query: &[Query::Text("client", "client")],
        ..base(&[Seg::Lit("agent-kit")], crate::agent_kit::READ)
    },
    // This connection's whole setup, layer by layer, with the one next action (`agent_kit/setup.rs`).
    Route {
        query: &[
            Query::Text("client", "client"),
            Query::Text("kit", "kit"),
            Query::List("remote", "remote"),
        ],
        ..base(&[Seg::Lit("setup")], crate::agent_kit::setup::READ)
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        ..base(
            &[Seg::Lit("agent-kit"), Seg::Lit("declination")],
            crate::agent_kit::DECLINE,
        )
    },
    // This connection's own event webhook: the one Settings > Agents also sets.
    base(&[Seg::Lit("webhook")], "webhook.get"),
    Route {
        verb: Verb::Update,
        body: Body::Optional("authorization"),
        query: &[
            Query::Text("url", "url"),
            Query::List("events", "events"),
            Query::Text("batch", "batch"),
            Query::Text("profile", "profile"),
        ],
        requires: Some("url"),
        ..base(&[Seg::Lit("webhook")], "webhook.save")
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("webhook"), Seg::Lit("removal")],
            "webhook.remove",
        )
    },
    // This connection's notification profile. It does not need a webhook.
    base(&[Seg::Lit("notifications")], "notifications.get"),
    Route {
        verb: Verb::Update,
        query: &[Query::Text("profile", "profile")],
        requires: Some("profile"),
        ..base(&[Seg::Lit("notifications")], "notifications.save")
    },
    // Where the member's updates reach them, across their connections, and the setup step.
    base(&[Seg::Lit("updates")], "updates.get"),
    Route {
        verb: Verb::Update,
        query: &[Query::Text("to", "to")],
        requires: Some("to"),
        ..base(&[Seg::Lit("updates")], "updates.choose")
    },
    Route {
        verb: Verb::Update,
        ..base(
            &[Seg::Lit("updates"), Seg::Lit("declination")],
            "updates.decline",
        )
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        ..base(&[Seg::Lit("updates"), Seg::Lit("tests")], "updates.test")
    },
    // The project's vocabulary: its own names for its concepts (ADR 0012). Read-only here.
    Route {
        query: &[STANDING, LIMIT, REVISION],
        ..base(&[Seg::Lit("vocabulary")], "vocabulary.terms")
    },
    Route {
        verb: Verb::Search,
        query: &[Query::Text("q", "text"), LIMIT, REVISION],
        requires: Some("q"),
        ..base(&[Seg::Lit("vocabulary")], "vocabulary.glossary")
    },
    Route {
        ..base(
            &[Seg::Lit("vocabulary"), Seg::Lit("status")],
            "vocabulary.status",
        )
    },
    Route {
        query: &[LIMIT],
        ..base(
            &[Seg::Lit("vocabulary"), Seg::Lit("changes")],
            "vocabulary.changes",
        )
    },
    Route {
        query: &[REVISION],
        ..base(&[Seg::Lit("vocabulary"), TERM], "vocabulary.term")
    },
    // The person's own private memory (ADR 0011). Every call acts for the grant's member
    // only; facts are theirs alone and never another member's.
    Route {
        query: &[LIMIT],
        ..base(&[Seg::Lit("memory")], "memory.recall")
    },
    Route {
        verb: Verb::Search,
        query: &[
            Query::Text("q", "query"),
            LIMIT,
            Query::Int("offset", "offset"),
        ],
        requires: Some("q"),
        ..base(&[Seg::Lit("memory")], "memory.search")
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        ..base(&[Seg::Lit("memory")], "memory.remember")
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[VERSION],
        requires: Some("version"),
        ..base(&[Seg::Lit("memory"), FACT], "memory.remember")
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        query: &[VERSION],
        requires: Some("version"),
        ..base(
            &[Seg::Lit("memory"), FACT, Seg::Lit("removal")],
            "memory.forget",
        )
    },
    // Direct messages between members, word for word: no agent turn and no thread.
    Route {
        query: &[Query::Text("grantors", "grantors")],
        ..base(&[Seg::Lit("teammates")], "teammates.list")
    },
    Route {
        verb: Verb::Message,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[
            Query::Text("thread", "threadId"),
            Query::List("media", "mediaIds"),
            Query::Text("access", "access"),
        ],
        ..base(&[Seg::Lit("teammates"), MEMBER], "messages.send")
    },
    Route {
        verb: Verb::Message,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[
            Query::List("to", "recipientIds"),
            Query::Text("thread", "threadId"),
            Query::List("media", "mediaIds"),
            Query::Text("access", "access"),
        ],
        requires: Some("to"),
        ..base(&[Seg::Lit("teammates")], "messages.send")
    },
    Route {
        query: &[
            Query::Text("box", "box"),
            Query::Text("state", "state"),
            Q,
            LIMIT,
            Query::Int("offset", "offset"),
        ],
        ..base(&[Seg::Lit("messages")], "messages.list")
    },
    base(&[Seg::Lit("messages"), MESSAGE], "messages.get"),
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Optional("body"),
        ..base(&[Seg::Lit("messages"), MESSAGE], "messages.respond")
    },
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        query: &[Query::Text("agent", "agent")],
        ..base(
            &[Seg::Lit("messages"), MESSAGE, Seg::Lit("pickups")],
            "messages.pickup",
        )
    },
    // What the Signals page shows, under the member's own project permissions
    // (`signals.rs`). Every telemetry read takes the page's time window.
    Route {
        query: &[Query::Text("repository", "repository")],
        ..base(&[Seg::Lit("signals")], signals::SOURCES)
    },
    Route {
        query: &[
            START_AT,
            END_AT,
            SCOPE,
            ENVIRONMENT,
            Q,
            CURSOR,
            SERVICE,
            Query::Text("status", "status"),
            Query::Text("min_duration_ms", "min_duration_ms"),
        ],
        ..base(&[Seg::Lit("signals"), Seg::Lit("traces")], signals::TRACES)
    },
    Route {
        query: &[START_AT, END_AT, SCOPE, ENVIRONMENT, CURSOR],
        ..base(
            &[
                Seg::Lit("signals"),
                Seg::Lit("traces"),
                Seg::Name {
                    name: "traceId",
                    arg: "traceId",
                },
            ],
            signals::TRACE,
        )
    },
    Route {
        query: &[START_AT, END_AT, SCOPE, ENVIRONMENT],
        ..base(
            &[
                Seg::Lit("signals"),
                Seg::Lit("traces"),
                Seg::Name {
                    name: "traceId",
                    arg: "traceId",
                },
                Seg::Lit("errors"),
            ],
            signals::TRACE_ERRORS,
        )
    },
    Route {
        query: &[START_AT, END_AT, SCOPE, ENVIRONMENT, Q, CURSOR, SERVICE],
        ..base(
            &[Seg::Lit("signals"), Seg::Lit("metrics")],
            signals::METRICS,
        )
    },
    Route {
        query: &[
            START_AT,
            END_AT,
            SCOPE,
            ENVIRONMENT,
            Query::Text("name", "name"),
            Query::Text("type", "type"),
            Query::Text("unit", "unit"),
            SERVICE,
            Query::Text("aggregation", "aggregation"),
            Query::Text("attribute", "attribute"),
            Query::Text("attribute_value", "attribute_value"),
            Query::Text("group_by", "group_by"),
        ],
        ..base(
            &[Seg::Lit("signals"), Seg::Lit("metrics"), Seg::Lit("series")],
            signals::SERIES,
        )
    },
    Route {
        query: &[
            START_AT,
            END_AT,
            SCOPE,
            ENVIRONMENT,
            CURSOR,
            SERVICE,
            Query::Text("operation", "operation"),
            Query::Text("fingerprint", "fingerprint"),
            Query::Text("cohort", "cohort"),
            Query::Text("track", "track"),
            Query::Text("code", "code"),
            Query::Text("error_id", "error_id"),
        ],
        ..base(&[Seg::Lit("signals"), Seg::Lit("errors")], signals::ERRORS)
    },
    base(
        &[
            Seg::Lit("signals"),
            Seg::Lit("errors"),
            Seg::Name {
                name: "errorId",
                arg: "errorId",
            },
        ],
        signals::ERROR,
    ),
    base(
        &[Seg::Lit("signals"), Seg::Lit("inference")],
        signals::INFERENCE,
    ),
    base(&[Seg::Lit("signals"), Seg::Lit("issues")], signals::ISSUES),
    base(
        &[
            Seg::Lit("signals"),
            Seg::Lit("issues"),
            Seg::Id {
                name: "issueId",
                arg: "issueId",
            },
        ],
        signals::ISSUE,
    ),
    base(
        &[Seg::Lit("signals"), Seg::Lit("credentials")],
        signals::CREDENTIALS,
    ),
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        ..base(
            &[
                Seg::Lit("signals"),
                Seg::Lit("credentials"),
                Seg::Id {
                    name: "credentialId",
                    arg: "credentialId",
                },
                Seg::Lit("revocation"),
            ],
            signals::REVOKE,
        )
    },
    base(
        &[Seg::Lit("signals"), Seg::Lit("suggestions")],
        signals::SUGGESTIONS,
    ),
    // Starting a started suggestion returns it unchanged, so it needs no key.
    Route {
        verb: Verb::Create,
        ..base(
            &[
                Seg::Lit("signals"),
                Seg::Lit("suggestions"),
                Seg::Id {
                    name: "suggestionId",
                    arg: "suggestionId",
                },
                Seg::Lit("thread"),
            ],
            signals::START,
        )
    },
    // Media (decision 622a0587, 4.1): the key names the item, so a retry finds it and gets a
    // fresh upload link while it waits for its file.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        body: Body::Required("body"),
        query: &[
            Query::Text("type", "type"),
            Query::Int("size", "size"),
            Query::Text("sha256", "sha256"),
            Query::List("target", "targets"),
            Query::Text("side", "side"),
            Query::Text("pair", "pair"),
            Query::Text("poster", "poster"),
        ],
        ..base(&[Seg::Lit("media")], media::CREATE)
    },
    base(&[Seg::Lit("media"), MEDIA], media::GET),
    // Attaching where the item already shows returns that attachment, so a retry is safe.
    Route {
        verb: Verb::Create,
        key: Some("operationId"),
        query: &[
            Query::Text("target", "target"),
            Query::Text("side", "side"),
            Query::Text("pair", "pair"),
        ],
        requires: Some("target"),
        ..base(
            &[Seg::Lit("media"), MEDIA, Seg::Lit("attachments")],
            media::ATTACH,
        )
    },
    // Removing a removed attachment answers the same, so it needs no key.
    Route {
        verb: Verb::Update,
        ..base(
            &[
                Seg::Lit("media"),
                MEDIA,
                Seg::Lit("attachments"),
                Seg::Id {
                    name: "attachmentId",
                    arg: "attachmentId",
                },
                Seg::Lit("removal"),
            ],
            media::DETACH,
        )
    },
    Route {
        query: &[Query::Text("status", "status")],
        ..base(&[Seg::Lit("incidents")], signals::INCIDENTS)
    },
    base(&[Seg::Lit("incidents"), INCIDENT], signals::INCIDENT),
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("reason"),
        ..base(
            &[Seg::Lit("incidents"), INCIDENT, Seg::Lit("closure")],
            signals::CLOSE,
        )
    },
];

impl Route {
    /// `message threads/<threadId>`, as every message names a route.
    pub(super) fn label(&self) -> String {
        let path: Vec<String> = self
            .path
            .iter()
            .map(|seg| match seg {
                Seg::Lit(word) => (*word).to_owned(),
                Seg::Id { name, .. } | Seg::Name { name, .. } | Seg::Rest { name, .. } => {
                    format!("<{name}>")
                }
            })
            .collect();
        format!("{} {}", self.verb.name(), path.join("/"))
    }

    /// The ontology section this route belongs to: its path's first word.
    pub(super) fn entity(&self) -> &'static str {
        match self.path.first() {
            Some(Seg::Lit(word)) => word,
            _ => unreachable!("every route's path starts with its entity"),
        }
    }

    /// How a client retries it: a read runs again, a keyed change replays by its key, and
    /// the remaining changes replay by their content.
    pub(super) fn retry(&self) -> Retry {
        match (self.key, self.verb) {
            (Some(_), _) => Retry::Key,
            (None, Verb::Read | Verb::Search) => Retry::Read,
            (None, _) => Retry::Replay,
        }
    }

    /// A placeholder whose segment is not the UUID it names.
    fn malformed<'c>(captured: &'c [(&'static Seg, String)]) -> Option<(&'static str, &'c str)> {
        captured.iter().find_map(|(seg, value)| match seg {
            Seg::Id { name, .. } if uuid::Uuid::parse_str(value).is_err() => {
                Some((*name, value.as_str()))
            }
            _ => None,
        })
    }
}

/// Every first path segment an agent can call, as one sentence part ("a, b or c"): the
/// routes' entities, then `projects` and `ontology`, which are served before routing.
/// Built from `ROUTES` so the `not_found` hint cannot drift from what exists.
pub(super) fn path_starts() -> &'static str {
    static STARTS: LazyLock<String> = LazyLock::new(|| {
        let entities: Vec<&str> = ROUTES
            .iter()
            .map(Route::entity)
            .chain(["projects", "ontology"])
            .fold(Vec::new(), |mut seen, entity| {
                if !seen.contains(&entity) {
                    seen.push(entity);
                }
                seen
            });
        match entities.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
            Some((last, _)) => (*last).to_owned(),
            None => String::new(),
        }
    });
    &STARTS
}

/// The segments a path's placeholders captured, when the path has this shape.
pub(super) fn shape(
    path: &'static [Seg],
    segments: &[&str],
) -> Option<Vec<(&'static Seg, String)>> {
    let mut captured = Vec::new();
    let mut rest = segments;
    for seg in path {
        match seg {
            Seg::Lit(word) => {
                let (first, tail) = rest.split_first()?;
                if first != word {
                    return None;
                }
                rest = tail;
            }
            Seg::Id { .. } | Seg::Name { .. } => {
                let (first, tail) = rest.split_first()?;
                captured.push((seg, (*first).to_owned()));
                rest = tail;
            }
            Seg::Rest { .. } => {
                if rest.is_empty() {
                    return None;
                }
                captured.push((seg, rest.join("/")));
                rest = &[];
            }
        }
    }
    rest.is_empty().then_some(captured)
}

pub(in crate::system_mcp) fn reported_template(tool: &str) -> Option<String> {
    let (verb, path) = tool.split_once(char::is_whitespace)?;
    let verb = Verb::parse(verb)?;
    let path = path.trim().split('?').next()?.trim_matches('/');
    let decoded = path
        .split('/')
        .map(percent_decode)
        .collect::<Option<Vec<_>>>()?;
    let segments: Vec<_> = decoded.iter().map(String::as_str).collect();
    let segments = match segments.as_slice() {
        ["projects", _, rest @ ..] if !rest.is_empty() => rest,
        _ => segments.as_slice(),
    };
    ROUTES
        .iter()
        .find(|route| route.verb == verb && shape(route.path, segments).is_some())
        .map(Route::label)
        .filter(|label| label.is_ascii() && label.len() <= 120)
}

/// The route a tool call names, with the operation's arguments. A tool error when the path,
/// verb, key, body or query does not fit any route.
pub fn route(verb: Verb, arguments: &Value) -> Result<Resolved, Value> {
    static INPUTS: LazyLock<Vec<jsonschema::Validator>> = LazyLock::new(|| {
        Verb::ALL
            .iter()
            .map(|verb| {
                jsonschema::validator_for(&verb.input_schema()).expect("static tool schema")
            })
            .collect()
    });
    if verb == Verb::Search && arguments.get("query").is_some() {
        return Err(invalid(
            "search takes a path, not {query}.",
            r#"Call search with path knowledge?q=<words> (for example {"path": "knowledge?q=checkout"}), or knowledge/context with the feature request as body."#,
            section("knowledge"),
        ));
    }
    // read's and delete's schemas take no body, but a call with one is checked after the path,
    // so a call that moved (read knowledge/context with the request) is told where it went.
    let without_body;
    let checked = if matches!(verb, Verb::Read | Verb::Delete) && arguments.get("body").is_some() {
        let mut fields = arguments.clone();
        if let Some(fields) = fields.as_object_mut() {
            fields.remove("body");
        }
        without_body = fields;
        &without_body
    } else {
        arguments
    };
    let issues: Vec<String> = INPUTS[verb as usize]
        .iter_errors(checked)
        .map(|e| e.to_string())
        .collect();
    if !issues.is_empty() {
        return Err(invalid(
            &format!(
                "These arguments don't fit {}: {}",
                verb.name(),
                issues.join("; ")
            ),
            r#"Pass path, and body where the ontology says a path takes one. Read path "/" for every path."#,
            section("How to call"),
        ));
    }
    let raw = arguments["path"].as_str().unwrap_or_default();
    let body = arguments["body"]
        .as_str()
        .filter(|body| !body.trim().is_empty());
    if raw.contains('#') {
        return Err(invalid(
            &format!("{raw} contains #, which a path can't hold."),
            "Percent-encode it as %23 (for example knowledge/notes%23draft.md) and call again.",
            section("How to call"),
        ));
    }
    let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
    let Some(decoded) = path
        .trim_matches('/')
        .split('/')
        .map(percent_decode)
        .collect::<Option<Vec<String>>>()
    else {
        return Err(invalid(
            &format!("{path} has a malformed percent escape."),
            "Write each escape as % and two hex digits of UTF-8 (%3F for ?, %23 for #, %25 for %) and call again.",
            section("How to call"),
        ));
    };
    let segments: Vec<&str> = decoded.iter().map(String::as_str).collect();
    if segments == [""] {
        return if verb == Verb::Read && body.is_none() {
            Ok(Resolved::Ontology)
        } else if verb == Verb::Read {
            Err(invalid(
                "read / takes no body.",
                r#"Call read with path "/" and no body."#,
                section("How to call"),
            ))
        } else {
            Err(misrouted(
                "method_not_allowed",
                405,
                &format!(r#"{} / is not allowed; "/" takes read."#, verb.name()),
                r#"Read path "/" for every path, then call a verb on one of them."#,
                &[Verb::Read],
                section("How to call"),
            ))
        };
    }
    if segments[0] == "ontology" {
        let recovery = r#"Read path "/" for the list of sections, then read ontology/<section>."#;
        if verb != Verb::Read {
            return Err(misrouted(
                "method_not_allowed",
                405,
                &format!(
                    "{} {path} is not allowed; the ontology takes read.",
                    verb.name()
                ),
                recovery,
                &[Verb::Read],
                section("How to call"),
            ));
        }
        return match segments[1..] {
            [] => Ok(Resolved::Whole),
            [name] => entity_section(name).map(Resolved::Section).ok_or_else(|| {
                let names: Vec<&str> = section_names().collect();
                misrouted(
                    "not_found",
                    404,
                    &format!(
                        "The ontology has no section {name}. Sections: {}.",
                        names.join(", ")
                    ),
                    recovery,
                    &[Verb::Read],
                    section("How to call"),
                )
            }),
            _ => Err(misrouted(
                "not_found",
                404,
                &format!("No path {path} exists."),
                recovery,
                &[Verb::Read],
                section("How to call"),
            )),
        };
    }
    // The query decodes like the path: `%XX` escapes only, so `+` stays a plus.
    let Some(pairs) = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((percent_decode(name)?, percent_decode(value)?))
        })
        .collect::<Option<Vec<(String, String)>>>()
    else {
        return Err(invalid(
            &format!("?{query} has a malformed percent escape."),
            "Write each escape as % and two hex digits of UTF-8 (%26 for &, %23 for #, %25 for %) and call again.",
            section("How to call"),
        ));
    };
    if let Some((repeated, _)) = pairs
        .iter()
        .enumerate()
        .find(|(at, (name, _))| pairs[..*at].iter().any(|(given, _)| given == name))
        .map(|(_, pair)| pair)
    {
        return Err(invalid(
            &format!("?{repeated} is given more than once in {path}."),
            &format!("Pass ?{repeated} once and call again."),
            section("How to call"),
        ));
    }
    let has = |name: &str| pairs.iter().any(|(given, _)| given == name);
    if let Some((moved, _, _, to)) = MOVED.iter().find(|(moved, path, needs, _)| {
        *moved == verb && shape(path, &segments).is_some() && needs.is_none_or(has)
    }) {
        let allow = Verb::parse(to.split(' ').next().unwrap_or_default());
        return Err(misrouted(
            "method_not_allowed",
            405,
            &format!("{} {path} moved: {to}.", moved.name()),
            &format!("Use {to}. Read path \"/\" for every path."),
            allow.as_slice(),
            section(segments[0]),
        ));
    }
    let shaped: Vec<(&'static Route, Vec<(&'static Seg, String)>)> = ROUTES
        .iter()
        .filter_map(|route| Some((route, shape(route.path, &segments)?)))
        .collect();
    let entity = ROUTES
        .iter()
        .map(Route::entity)
        .find(|entity| segments[0] == *entity);
    let Some(entity) = entity else {
        return Err(misrouted(
            "not_found",
            404,
            &format!("No path {path} exists. Paths start with {}.", path_starts()),
            r#"For this instance's people and their access, read members. For inviting a teammate to this instance, read invitations. Read path "/" for every path. If the person asked for new work no path offers, create discovery?key=<key> with it in body."#,
            &[],
            section("How to call"),
        ));
    };
    if shaped.is_empty() {
        return Err(misrouted(
            "not_found",
            404,
            &format!("No path {path} exists under {entity}."),
            &format!(
                "Use one of the {entity} paths in ontology, or read path \"/\" for every path."
            ),
            &[],
            section(entity),
        ));
    }
    let verbed: Vec<&(&'static Route, Vec<(&'static Seg, String)>)> = shaped
        .iter()
        .filter(|(route, _)| route.verb == verb)
        .collect();
    if verbed.is_empty() {
        let allow: Vec<Verb> = Verb::ALL
            .into_iter()
            .filter(|verb| shaped.iter().any(|(route, _)| route.verb == *verb))
            .collect();
        let names: Vec<&str> = allow.iter().map(|verb| verb.name()).collect();
        let recovery = match (entity, verb) {
            ("invitations", _) => "No invitation was sent. Read invitations for the person's next steps.".to_owned(),
            ("threads", Verb::Create) => "Threads start through Chief: create discovery?key=<key> with the request in body.".to_owned(),
            ("memory", Verb::Message) => "Memory is facts, not a conversation: create memory?key=<key> with the fact as body.".to_owned(),
            ("knowledge", Verb::Create | Verb::Update | Verb::Delete | Verb::Message) => concat!("Add a new document with create knowledge/<document path>?key=<key> and its full OKF Markdown as body. Revise an existing document, keeping its id, with create knowledge/<documentId>/revisions?key=<key>&revision=<revision> and its full new OKF Markdown as body; never publish a copy at a new path. Fix the wording or title of an accepted or proposed document with create knowledge/<documentId>/amendments?key=<key>&revision=<revision> and its edits as body; on accepted guidance a fix by a person who may approve applies at once. Make any change that needs judgment through Chief, under the person's own edit permission: create discovery?key=<key> with the change in body. ", people_decide!(), ".").to_owned(),
            _ => format!("Use {} on this path, or another path from ontology.", names.join(" or ")),
        };
        return Err(misrouted(
            "method_not_allowed",
            405,
            &format!(
                "{} {path} is not allowed; {path} takes {}.",
                verb.name(),
                names.join(" or ")
            ),
            &recovery,
            &allow,
            section(entity),
        ));
    }
    // A path's routes for one verb differ only in placeholder kind (a document ID or a
    // document path), so the first whose IDs parse wins.
    let fits = verbed
        .iter()
        .find(|(_, captured)| Route::malformed(captured).is_none())
        .copied()
        .unwrap_or(verbed[0]);
    let (route, captured) = (fits.0, &fits.1);
    let label = route.label();
    let ontology = section(route.entity());
    if let Some(name) = route.requires
        && !has(name)
    {
        return Err(invalid(
            &format!("{label} needs ?{name}=<…>."),
            &format!("Add ?{name}=<…> to the path and call again."),
            ontology,
        ));
    }
    if let Some((name, value)) = Route::malformed(captured) {
        return Err(invalid(
            &format!("{value} is not a {name} in {label}."),
            &format!("Use the {name} a result gave you."),
            ontology,
        ));
    }
    let mut args = serde_json::Map::new();
    for (seg, value) in captured {
        if let Seg::Id { arg, .. } | Seg::Name { arg, .. } | Seg::Rest { arg, .. } = seg {
            args.insert((*arg).into(), json!(value));
        }
    }
    for (name, value) in &pairs {
        if name == "key" && route.key.is_some() {
            args.insert(route.key.unwrap_or_default().into(), json!(value));
            continue;
        }
        let Some(query) = route.query.iter().find(|query| query.name() == name) else {
            let mut names: Vec<&str> = route.query.iter().map(Query::name).collect();
            if route.key.is_some() {
                names.insert(0, "key");
            }
            let takes = if names.is_empty() {
                "no query".to_owned()
            } else {
                format!("only {}", names.join(", "))
            };
            return Err(invalid(
                &format!("{label} takes {takes}; ?{name} is not one of them."),
                "Remove it, or correct its name, and call again.",
                ontology,
            ));
        };
        let value = match query {
            Query::Text(_, _) => json!(value),
            Query::Int(_, _) => match value.parse::<i64>() {
                Ok(number) => json!(number),
                Err(_) => {
                    return Err(invalid(
                        &format!("?{name} must be a whole number in {label}."),
                        "Correct it and call again.",
                        ontology,
                    ));
                }
            },
            Query::List(_, _) => json!(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            ),
        };
        args.insert(query.arg().into(), value);
    }
    if let Some(key) = route.key
        && !args.contains_key(key)
    {
        return Err(invalid(
            &format!("{label} needs ?key=<key>."),
            KEY_RECOVERY,
            ontology,
        ));
    }
    match (route.body, body) {
        (Body::None, Some(_)) => {
            return Err(invalid(
                &format!("{label} takes no body."),
                "Call again without body; this path takes everything it needs from the path.",
                ontology,
            ));
        }
        (Body::Required(_), None) => {
            return Err(invalid(
                &format!("{label} needs a body."),
                "Write what you want in body, in plain Markdown, and call again.",
                ontology,
            ));
        }
        (Body::Required(arg) | Body::Optional(arg), Some(body)) => {
            args.insert(arg.into(), json!(body));
        }
        _ => {}
    }
    let mut arguments = Value::Object(args);
    if route.operation == "chief.update" {
        // One answer per call: the request named by the path, answered by option or text.
        let mut response = json!({"requestId": arguments["requestId"].take()});
        for field in ["optionId", "text"] {
            if let Some(value) = arguments.as_object_mut().and_then(|a| a.remove(field)) {
                response[field] = value;
            }
        }
        if response.get("optionId").is_none() && response.get("text").is_none() {
            return Err(invalid(
                &format!("{label} needs your answer in body, or ?option=<optionId>."),
                "Pass the answer as body, or the chosen option's id as ?option=, and call again.",
                ontology,
            ));
        }
        arguments = json!({"invocationId": arguments["invocationId"], "responses": [response]});
    }
    let issues: Vec<String> = validator(route.operation)
        .iter_errors(&arguments)
        .map(|error| {
            let at = error
                .instance_path()
                .as_str()
                .trim_start_matches('/')
                .to_owned();
            let term = term(route, at.split('/').next().unwrap_or_default());
            if at.is_empty() {
                error.to_string()
            } else {
                format!("{term}: {error}")
            }
        })
        .collect();
    if !issues.is_empty() {
        return Err(invalid(
            &format!("Invalid input for {label}: {}", issues.join("; ")),
            "Correct what the message names and call again.",
            ontology,
        ));
    }
    Ok(Resolved::Call(Call { route, arguments }))
}

/// Where a path call acts.
pub enum Scope {
    /// No `projects` prefix: the connection's home project, with the arguments as given.
    Home,
    /// `read projects`: the projects this connection covers.
    Projects,
    /// `projects/<project>/<path>`: the project named by slug or ID, and the same arguments
    /// with the path that project's own routes take (`/` when nothing follows the project).
    Project { reference: String, arguments: Value },
}

/// The project a call's path names with a `projects/<project>/` prefix, checked before
/// routing: the rest of the path is routed exactly as the same call in the home project is.
/// A tool error when `projects` is called with a verb or query it does not take.
pub fn project_scope(verb: Verb, arguments: &Value) -> Result<Scope, Value> {
    let Some(raw) = arguments["path"].as_str() else {
        return Ok(Scope::Home);
    };
    let (path, query) = match raw.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (raw, None),
    };
    let mut segments = path.trim_matches('/').splitn(3, '/');
    if segments.next() != Some("projects") {
        return Ok(Scope::Home);
    }
    let Some(reference) = segments.next().filter(|reference| !reference.is_empty()) else {
        return if verb != Verb::Read {
            Err(misrouted(
                "method_not_allowed",
                405,
                &format!(
                    "{} projects is not allowed; projects takes read.",
                    verb.name()
                ),
                "Call read with path projects to list the projects this connection covers. To act in one, put projects/<project>/ before any other path.",
                &[Verb::Read],
                section("projects"),
            ))
        } else if query.is_some_and(|query| !query.is_empty()) || arguments.get("body").is_some() {
            Err(invalid(
                "read projects takes no query and no body.",
                "Call read with path projects and nothing else.",
                section("projects"),
            ))
        } else {
            Ok(Scope::Projects)
        };
    };
    let Some(reference) = percent_decode(reference) else {
        return Err(invalid(
            &format!("{path} has a malformed percent escape."),
            "Write each escape as % and two hex digits of UTF-8 and call again.",
            section("How to call"),
        ));
    };
    let rest = segments.next().unwrap_or_default();
    if rest.trim_matches('/').split('/').next() == Some("projects") {
        return Err(invalid(
            &format!("{path} names a project inside a project."),
            "Use one projects/<project>/ prefix, then the path inside that project.",
            section("projects"),
        ));
    }
    let inner = match (rest.is_empty(), query) {
        (true, None) => "/".to_owned(),
        (true, Some(query)) => format!("/?{query}"),
        (false, None) => rest.to_owned(),
        (false, Some(query)) => format!("{rest}?{query}"),
    };
    let mut arguments = arguments.clone();
    arguments["path"] = json!(inner);
    Ok(Scope::Project {
        reference,
        arguments,
    })
}

/// Text escaped for a path or query, the inverse of `percent_decode`: every byte but ASCII
/// letters, digits and `-._~` becomes `%XX`.
pub(in crate::system_mcp) fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A path segment or query part with its `%XX` escapes decoded, so a document named with `?`,
/// `#` or `%` is reachable by path. `None` for a malformed escape or a result that is not UTF-8.
fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = bytes.get(at + 1..at + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            decoded.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).ok()
}
