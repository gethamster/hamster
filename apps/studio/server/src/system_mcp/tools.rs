//! System's MCP tools: `create`, `read`, `update`, `delete`, `search` and `message`. Each takes
//! a resource path from the ontology (`ontology.md`, served by `read /` and as `system://ontology`) and,
//! where a path says so, a freeform Markdown body. A route turns the verb and path into one
//! Studio operation under the caller's verified grant; the arguments it builds are checked
//! against that operation's own strict schema. Tool names, paths and the ontology are the
//! public contract; keep them stable.
use crate::error::AppError;
use axum::response::IntoResponse;
use serde_json::{Value, json};
use std::sync::LazyLock;

/// The contract an agent reads: every path, what each verb does on it, and the rules.
pub const ONTOLOGY: &str = include_str!("ontology.md");
pub const ONTOLOGY_URI: &str = "system://ontology";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Create,
    Read,
    Update,
    Delete,
    Search,
    Message,
}

impl Verb {
    const ALL: [Verb; 6] = [
        Verb::Create,
        Verb::Read,
        Verb::Update,
        Verb::Delete,
        Verb::Search,
        Verb::Message,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Verb::Create => "create",
            Verb::Read => "read",
            Verb::Update => "update",
            Verb::Delete => "delete",
            Verb::Search => "search",
            Verb::Message => "message",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|verb| verb.name() == name)
    }

    fn description(self) -> &'static str {
        match self {
            Verb::Search => {
                r#"Search your team's published knowledge by path: words (knowledge?q=…) or the guidance a feature request must follow (knowledge/context, with the request as body). Read path "/" for the ontology."#
            }
            Verb::Read => {
                r#"Read one thing or list a collection in your team's System by path: delivery threads, Discovery agent asks, published knowledge. Read path "/" first: it returns the ontology, every path and what each verb does on it."#
            }
            Verb::Create => {
                r#"Create something new in your team's System by path: ask the Discovery agent for new research, a knowledge change or new delivery the person asked for (create discovery, with the request as body), or retry a delivery. To look something up, use search or read. Read path "/" for the ontology."#
            }
            Verb::Update => {
                r#"Update something that exists in your team's System by path: answer a delivery thread's question or a Discovery agent's request, with the answer as body. Read path "/" for the ontology."#
            }
            Verb::Delete => {
                r#"Delete something in your team's System by path: cancel a Discovery agent ask (discovery/<invocationId>). Read path "/" for the ontology."#
            }
            Verb::Message => {
                r#"Send a message to an agent conversation by path, with the message as body: steer a delivery thread (threads/<threadId>) or follow up a Discovery ask (discovery/<invocationId>). Read path "/" for the ontology."#
            }
        }
    }

    /// A person-readable name, shown by clients that list tools.
    fn title(self) -> &'static str {
        match self {
            Verb::Create => "Create in System",
            Verb::Read => "Read from System",
            Verb::Update => "Update in System",
            Verb::Delete => "Delete from System",
            Verb::Search => "Search System",
            Verb::Message => "Message a System agent",
        }
    }

    /// Hints for the worst effect any of the verb's routes has, so a client that approves by
    /// hint never runs more than it agreed to. `create` and `message` start agent turns
    /// (Discovery asks, steering, retries) and `update` resumes one with an answer; those turns
    /// can fetch from the web and write knowledge checkpoints. `delete` cancels an ask inside
    /// Studio. Every change is keyed in its path or replays by its content, so the same
    /// arguments apply at most once: each tool is idempotent.
    fn annotations(self) -> Value {
        let mut hints = match self {
            Verb::Search | Verb::Read => {
                json!({"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false})
            }
            Verb::Create | Verb::Message | Verb::Update => {
                json!({"readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": true})
            }
            Verb::Delete => {
                json!({"readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false})
            }
        };
        hints["title"] = json!(self.title());
        hints
    }

    fn input_schema(self) -> Value {
        let example = match self {
            Verb::Search => "knowledge?q=checkout or knowledge/context",
            Verb::Read => "threads, threads/<threadId> or knowledge/<documentId>",
            Verb::Create => "discovery?key=<key>",
            Verb::Update => "threads/<threadId>/questions/<questionId>?key=<key>",
            Verb::Delete => "discovery/<invocationId>",
            Verb::Message => "threads/<threadId>?key=<key>",
        };
        let path = json!({"type":"string","description":format!(r#"Resource path from the ontology, with an optional ?query, for example {example}. Read path "/" for every path."#)});
        let body = json!({"type":"string","description":"Freeform Markdown for this call. Only paths that say they take a body use it."});
        match self {
            Verb::Read | Verb::Delete => {
                json!({"type":"object","properties":{"path":path},"required":["path"],"additionalProperties":false})
            }
            Verb::Message => {
                let body = json!({"type":"string","minLength":1,"description":"The message, in freeform Markdown, for the agent that receives it."});
                json!({"type":"object","properties":{"path":path,"body":body},"required":["path","body"],"additionalProperties":false})
            }
            _ => {
                json!({"type":"object","properties":{"path":path,"body":body},"required":["path"],"additionalProperties":false})
            }
        }
    }
}

/// Every route as `verb path`, for checking that the handshake instructions list them all.
#[cfg(test)]
pub fn route_paths() -> Vec<String> {
    ROUTES.iter().map(Route::label).collect()
}

/// Tool definitions as `tools/list` returns them.
pub fn definitions() -> Vec<Value> {
    Verb::ALL
        .into_iter()
        .map(|verb| {
            json!({
                "name": verb.name(),
                "title": verb.title(),
                "description": verb.description(),
                "inputSchema": verb.input_schema(),
                "annotations": verb.annotations(),
                // Claude Code defers tool definitions behind tool search; System's tools are
                // small and generically named, so they load with the session.
                "_meta": {"anthropic/alwaysLoad": true},
            })
        })
        .collect()
}

/// Tool names clients may have cached or expect, from the one-tool-per-operation surface, the
/// per-entity surface and the standard `fetch` this server doesn't offer, with the call that
/// replaces each. Used only to name the replacement.
const REPLACED: [(&str, &str); 19] = [
    (
        "discovery_ask",
        "create with path discovery?key=<key> and the message as body",
    ),
    (
        "discovery_status",
        "read with path discovery/<invocationId>",
    ),
    (
        "discovery_reply",
        "update with path discovery/<invocationId>/requests/<requestId> and the answer as body",
    ),
    ("knowledge_search", "search with path knowledge?q=<words>"),
    ("knowledge_list", "read with path knowledge"),
    (
        "knowledge_get",
        "read with path knowledge/<documentId> or knowledge/<document path>",
    ),
    (
        "knowledge_links",
        "read with path knowledge/<documentId>/links",
    ),
    (
        "knowledge_context",
        "search with path knowledge/context and the feature request as body",
    ),
    ("threads_list", "read with path threads"),
    ("thread_status", "read with path threads/<threadId>"),
    (
        "thread_steer",
        "message with path threads/<threadId>?key=<key> and the guidance as body",
    ),
    (
        "thread_answer",
        "update with path threads/<threadId>/questions/<questionId>?key=<key> and the answer as body",
    ),
    (
        "thread_retry",
        "create with path threads/<threadId>/deliveries/<deliveryId>/retries?key=<key>",
    ),
    ("discovery_read", "read with path discovery/<invocationId>"),
    (
        "discovery_write",
        "create with path discovery?key=<key> to ask, or update with path discovery/<invocationId>/requests/<requestId> to reply",
    ),
    (
        "knowledge_read",
        "read with path knowledge, or search with path knowledge?q=<words>",
    ),
    (
        "thread_read",
        "read with path threads or threads/<threadId>",
    ),
    (
        "thread_write",
        "message with path threads/<threadId>?key=<key> to steer, update with path threads/<threadId>/questions/<questionId>?key=<key> to answer, or create with path threads/<threadId>/deliveries/<deliveryId>/retries?key=<key> to retry",
    ),
    ("fetch", "read with path knowledge/<documentId>"),
];

/// Paths a verb no longer takes because another verb does, with the call that replaced each.
/// Checked before routing, so a call cached from an earlier surface learns its new form.
static MOVED: [(Verb, &[Seg], Option<&str>, &str); 5] = [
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
        &[Seg::Lit("discovery"), INVOCATION],
        Some("state"),
        "delete with path discovery/<invocationId> to cancel the ask",
    ),
];

/// The refusal for a tool name that does not exist, naming the replacement of a former tool.
pub fn unknown_tool(name: &str) -> String {
    match REPLACED.iter().find(|(old, _)| *old == name) {
        Some((_, replacement)) => {
            format!(r#"Unknown tool {name}. Use {replacement}. Read path "/" for every path."#)
        }
        None => format!(
            r#"Unknown tool {name}. Use create, read, update, delete, search or message with a path; read path "/" for every path."#
        ),
    }
}

/// One segment of a route's path.
enum Seg {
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
enum Query {
    Text(&'static str, &'static str),
    Int(&'static str, &'static str),
    /// Comma-joined values, passed as an array.
    List(&'static str, &'static str),
}

impl Query {
    fn name(&self) -> &'static str {
        match self {
            Query::Text(name, _) | Query::Int(name, _) | Query::List(name, _) => name,
        }
    }

    /// The operation argument this query sets.
    fn arg(&self) -> &'static str {
        match self {
            Query::Text(_, arg) | Query::Int(_, arg) | Query::List(_, arg) => arg,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Body {
    None,
    /// Passed as this argument; the call is refused without it.
    Required(&'static str),
    Optional(&'static str),
}

/// How a client safely retries a route after an uncertain or failed call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    /// A read changes nothing; it can simply run again.
    Read,
    /// A change keyed by `?key=` applies at most once per key.
    Key,
    /// Repeating the same call has no further effect.
    Replay,
}

/// What a projected read returns when the parent result has no such field.
#[derive(Clone, Copy)]
enum Empty {
    List,
    Map,
}

/// One verb on one path: the Studio operation it runs and how its arguments are built.
struct Route {
    verb: Verb,
    path: &'static [Seg],
    /// The operation's ontology section: `discovery`, `threads` or `knowledge`.
    entity: &'static str,
    operation: &'static str,
    /// The argument `?key=` sets; required when present.
    key: Option<&'static str>,
    body: Body,
    query: &'static [Query],
    /// A query name this route needs; a path's other routes take the call without it.
    requires: Option<&'static str>,
    /// Return only this field of the operation's result.
    project: Option<(&'static str, Empty)>,
    retry: Retry,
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
const LIMIT: Query = Query::Int("limit", "limit");
const REVISION: Query = Query::Text("revision", "revision");
const STANDING: Query = Query::Text("standing", "standing");

const fn read(entity: &'static str, path: &'static [Seg], operation: &'static str) -> Route {
    Route {
        verb: Verb::Read,
        path,
        entity,
        operation,
        key: None,
        body: Body::None,
        query: &[],
        requires: None,
        project: None,
        retry: Retry::Read,
    }
}

static ROUTES: [Route; 19] = [
    read("threads", &[Seg::Lit("threads")], "threads.list"),
    read("threads", &[Seg::Lit("threads"), THREAD], "team.get"),
    Route {
        project: Some(("questions", Empty::List)),
        ..read(
            "threads",
            &[Seg::Lit("threads"), THREAD, Seg::Lit("questions")],
            "team.get",
        )
    },
    Route {
        project: Some(("deliveries", Empty::List)),
        ..read(
            "threads",
            &[Seg::Lit("threads"), THREAD, Seg::Lit("deliveries")],
            "team.get",
        )
    },
    Route {
        verb: Verb::Message,
        key: Some("operationId"),
        body: Body::Required("message"),
        retry: Retry::Key,
        ..read("threads", &[Seg::Lit("threads"), THREAD], "team.message")
    },
    Route {
        verb: Verb::Update,
        key: Some("operationId"),
        body: Body::Required("answer"),
        retry: Retry::Key,
        ..read(
            "threads",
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
        retry: Retry::Key,
        ..read(
            "threads",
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
    Route {
        verb: Verb::Create,
        key: Some("idempotencyKey"),
        body: Body::Required("message"),
        retry: Retry::Key,
        ..read("discovery", &[Seg::Lit("discovery")], "chief.start")
    },
    Route {
        verb: Verb::Message,
        key: Some("idempotencyKey"),
        body: Body::Required("message"),
        retry: Retry::Key,
        ..read(
            "discovery",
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
    read(
        "discovery",
        &[Seg::Lit("discovery"), INVOCATION],
        "chief.get",
    ),
    Route {
        project: Some(("inputRequests", Empty::Map)),
        ..read(
            "discovery",
            &[Seg::Lit("discovery"), INVOCATION, Seg::Lit("requests")],
            "chief.get",
        )
    },
    Route {
        verb: Verb::Update,
        body: Body::Optional("text"),
        query: &[Query::Text("option", "optionId")],
        retry: Retry::Replay,
        ..read(
            "discovery",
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
    Route {
        verb: Verb::Delete,
        retry: Retry::Replay,
        ..read(
            "discovery",
            &[Seg::Lit("discovery"), INVOCATION],
            "chief.cancel",
        )
    },
    Route {
        verb: Verb::Search,
        query: &[Query::Text("q", "query"), STANDING, LIMIT, REVISION],
        requires: Some("q"),
        ..read("knowledge", &[Seg::Lit("knowledge")], "knowledge.search")
    },
    Route {
        query: &[Query::List("type", "types"), STANDING, LIMIT, REVISION],
        ..read("knowledge", &[Seg::Lit("knowledge")], "knowledge.list")
    },
    Route {
        verb: Verb::Search,
        body: Body::Required("request"),
        query: &[Query::List("seed", "seeds"), REVISION],
        ..read(
            "knowledge",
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
        ..read(
            "knowledge",
            &[Seg::Lit("knowledge"), DOCUMENT, Seg::Lit("links")],
            "knowledge.neighbors",
        )
    },
    Route {
        query: &[REVISION],
        ..read(
            "knowledge",
            &[Seg::Lit("knowledge"), DOCUMENT],
            "knowledge.get",
        )
    },
    Route {
        query: &[REVISION],
        ..read(
            "knowledge",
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
];

impl Route {
    /// `message threads/<threadId>`, as every message names a route.
    fn label(&self) -> String {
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
        if path.is_empty() {
            self.verb.name().to_owned()
        } else {
            format!("{} {}", self.verb.name(), path.join("/"))
        }
    }

    /// The segments this path's placeholders captured, when its shape matches.
    fn shape(&self, segments: &[&str]) -> Option<Vec<(&'static Seg, String)>> {
        shape(self.path, segments)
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

/// The segments a path's placeholders captured, when the path has this shape.
fn shape(path: &'static [Seg], segments: &[&str]) -> Option<Vec<(&'static Seg, String)>> {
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

/// Studio operations these tools may call, each with its own strict input schema. Anything
/// else is refused before Studio.
fn schemas() -> Vec<(&'static str, Value)> {
    let uuid = || json!({"type":"string","format":"uuid"});
    let key =
        || json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._:-]+$"});
    let text = || json!({"type":"string","minLength":1});
    let standing =
        || json!({"type":"string","enum":["accepted","proposed","historical","reference"]});
    let strings = || json!({"type":"array","items":{"type":"string"}});
    let object = |properties: Value, required: &[&str]| json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    vec![
        (
            "chief.start",
            object(
                json!({"message":text(),"idempotencyKey":key(),"continueInvocationId":uuid()}),
                &["message", "idempotencyKey"],
            ),
        ),
        (
            "chief.get",
            object(json!({"invocationId":uuid()}), &["invocationId"]),
        ),
        (
            "chief.update",
            object(
                json!({"invocationId":uuid(),"responses":{"type":"array","minItems":1,"maxItems":64,"items":object(
                    json!({"requestId":text(),"optionId":text(),"text":text()}),
                    &["requestId"],
                )}}),
                &["invocationId", "responses"],
            ),
        ),
        (
            "chief.cancel",
            object(json!({"invocationId":uuid()}), &["invocationId"]),
        ),
        (
            "knowledge.list",
            object(
                json!({"types":strings(),"standing":standing(),"limit":{"type":"integer","minimum":1,"maximum":500},"revision":uuid()}),
                &[],
            ),
        ),
        (
            "knowledge.search",
            object(
                json!({"query":text(),"standing":standing(),"limit":{"type":"integer","minimum":1,"maximum":50},"revision":uuid()}),
                &["query"],
            ),
        ),
        (
            "knowledge.get",
            object(json!({"id":uuid(),"path":text(),"revision":uuid()}), &[]),
        ),
        (
            "knowledge.neighbors",
            object(
                json!({"id":uuid(),"depth":{"type":"integer","minimum":1,"maximum":4},"rels":strings(),"direction":{"type":"string","enum":["in","out","both"]},"limit":{"type":"integer","minimum":1,"maximum":100},"revision":uuid()}),
                &["id"],
            ),
        ),
        (
            "knowledge.context",
            object(
                json!({"request":text(),"seeds":{"type":"array","maxItems":20,"items":uuid()},"revision":uuid()}),
                &["request"],
            ),
        ),
        ("threads.list", object(json!({}), &[])),
        (
            "team.get",
            object(json!({"threadId":uuid()}), &["threadId"]),
        ),
        (
            "team.message",
            object(
                json!({"threadId":uuid(),"operationId":key(),"message":text()}),
                &["threadId", "operationId", "message"],
            ),
        ),
        (
            "team.answer",
            object(
                json!({"threadId":uuid(),"questionId":uuid(),"operationId":key(),"answer":text()}),
                &["threadId", "questionId", "operationId", "answer"],
            ),
        ),
        (
            "team.retry",
            object(
                json!({"threadId":uuid(),"deliveryId":uuid(),"operationId":key()}),
                &["threadId", "deliveryId", "operationId"],
            ),
        ),
    ]
}

/// Each operation's compiled schema, formats included: route IDs, keys and revisions are checked
/// before Studio sees them.
static VALIDATORS: LazyLock<Vec<(&'static str, jsonschema::Validator)>> = LazyLock::new(|| {
    schemas()
        .into_iter()
        .map(|(operation, schema)| {
            let validator = jsonschema::options()
                .should_validate_formats(true)
                .build(&schema)
                .expect("static System MCP operation schema");
            (operation, validator)
        })
        .collect()
});

fn validator(operation: &str) -> &'static jsonschema::Validator {
    VALIDATORS
        .iter()
        .find(|(name, _)| *name == operation)
        .map(|(_, validator)| validator)
        .expect("every route's operation has a schema")
}

/// The `## title` section of the ontology, heading included.
fn section(title: &str) -> &'static str {
    let heading = format!("## {title}\n");
    let Some(start) = ONTOLOGY.find(&heading) else {
        return ONTOLOGY;
    };
    let end = ONTOLOGY[start + heading.len()..]
        .find("\n## ")
        .map_or(ONTOLOGY.len(), |offset| start + heading.len() + offset + 1);
    ONTOLOGY[start..end].trim_end()
}

/// A structured content value as an MCP tool result.
fn result(structured: Value, error: bool) -> Value {
    json!({
        "content": [{"type":"text","text":structured.to_string()}],
        "structuredContent": structured,
        "isError": error,
    })
}

fn error(code: &str, status: u16, message: &str, recovery: &str) -> Value {
    json!({"error":{"code":code,"status":status,"message":message,"retryable":status >= 500,"recovery":recovery}})
}

/// A refusal for a path or verb that doesn't exist: what is allowed there, and the part of
/// the ontology that teaches it.
fn misrouted(
    code: &str,
    status: u16,
    message: &str,
    recovery: &str,
    allow: &[Verb],
    ontology: &str,
) -> Value {
    let mut refusal = error(code, status, message, recovery);
    refusal["error"]["allow"] = json!(allow.iter().map(|verb| verb.name()).collect::<Vec<_>>());
    refusal["error"]["ontology"] = json!(ontology);
    result(refusal, true)
}

fn invalid(message: &str, recovery: &str, ontology: &str) -> Value {
    let mut refusal = error("invalid_input", 400, message, recovery);
    refusal["error"]["ontology"] = json!(ontology);
    result(refusal, true)
}

const KEY_RECOVERY: &str = "Add ?key= with a stable ID you make up for this one change: 1 to 128 letters, digits, ., :, _ or - (for example ?key=steer-checkout-1). Retry an uncertain result with the same key and body; a new key is a new change.";

/// A call `tools/call` runs: the route, and the Studio operation's arguments built from the
/// path, query and body.
pub struct Call {
    route: &'static Route,
    pub arguments: Value,
}

impl Call {
    pub fn operation(&self) -> &'static str {
        self.route.operation
    }
}

pub enum Resolved {
    /// `read /`: the ontology itself.
    Ontology,
    Call(Call),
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
                "Invalid arguments for {}: {}",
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
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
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
        .filter_map(|route| Some((route, route.shape(&segments)?)))
        .collect();
    let entity = ROUTES
        .iter()
        .map(|route| route.entity)
        .find(|entity| segments[0] == *entity);
    let Some(entity) = entity else {
        return Err(misrouted(
            "not_found",
            404,
            &format!("No path {path} exists. Paths start with discovery, threads or knowledge."),
            r#"Read path "/" for every path. If the person asked for new work no path offers, create discovery?key=<key> with it in body."#,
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
            ("threads", Verb::Create) => "Threads start through the Discovery agent: create discovery?key=<key> with the request in body.".to_owned(),
            ("knowledge", Verb::Create | Verb::Update | Verb::Delete | Verb::Message) => "Knowledge changes go through the Discovery agent: create discovery?key=<key> with the change in body. Accepting a proposal is a person's decision in Studio; give them the studioUrl.".to_owned(),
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
    let fits = verbed
        .iter()
        .filter(|(route, _)| route.requires.is_none_or(has))
        .find(|(_, captured)| Route::malformed(captured).is_none())
        .or_else(|| {
            verbed
                .iter()
                .find(|(route, _)| route.requires.is_none_or(has))
        })
        .copied()
        .unwrap_or(verbed[0]);
    let (route, captured) = (fits.0, &fits.1);
    let label = route.label();
    let ontology = section(route.entity);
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

/// A path segment with its `%XX` escapes decoded, so a document named with `?`, `#` or `%`
/// is reachable by path. `None` for a malformed escape or a result that is not UTF-8.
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

/// How the ontology names an operation argument of this route: `?key`, `body`, `?limit`,
/// `<threadId>`.
fn term(route: &Route, arg: &str) -> String {
    if route.key == Some(arg) {
        return "?key".into();
    }
    if matches!(route.body, Body::Required(a) | Body::Optional(a) if a == arg)
        || (route.operation == "chief.update" && arg == "responses")
    {
        return "body".into();
    }
    if let Some(query) = route.query.iter().find(|query| query.arg() == arg) {
        return format!("?{}", query.name());
    }
    route
        .path
        .iter()
        .find_map(|seg| match seg {
            Seg::Id { name, arg: a } | Seg::Name { name, arg: a } | Seg::Rest { name, arg: a }
                if *a == arg =>
            {
                Some(format!("<{name}>"))
            }
            _ => None,
        })
        .unwrap_or_else(|| arg.to_owned())
}

/// `read /` as a tool result: the ontology, then the knowledge types the team's published
/// documents use, from `knowledge.list` (`None` when that read failed). Types are the team's
/// own and written into each document, so they are marked untrusted.
pub fn ontology(knowledge: Option<&Value>) -> Value {
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for kind in knowledge
        .and_then(|listed| listed["documents"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|document| document["type"].as_str())
    {
        *counts.entry(kind).or_default() += 1;
    }
    let (section, listed) = match knowledge {
        None => (
            "They couldn't be read just now; each document in `read knowledge` names its type."
                .to_owned(),
            Value::Null,
        ),
        Some(listed) if listed["revision"].is_null() => (
            "Nothing is published yet, so there are no types.".to_owned(),
            json!({"revision": null, "types": []}),
        ),
        Some(listed) => {
            let named: Vec<String> = counts
                .iter()
                .map(|(kind, count)| format!("`{kind}` ({count})"))
                .collect();
            let types: Vec<Value> = counts
                .iter()
                .map(|(kind, count)| json!({"type": kind, "documents": count}))
                .collect();
            let revision = listed["revision"].as_str().unwrap_or_default();
            let summary = match counts.keys().next() {
                Some(first) => format!(
                    "At revision {revision}, the documents you can read use: {}. To list one kind, filter by its type instead of listing everything, for example `read knowledge?type={}`.",
                    named.join(", "),
                    url::form_urlencoded::byte_serialize(first.as_bytes()).collect::<String>()
                ),
                None => format!("At revision {revision}, there are no documents you can read."),
            };
            (
                summary,
                json!({"revision": listed["revision"], "types": types}),
            )
        }
    };
    let text = format!("{ONTOLOGY}\n## Your team's knowledge types\n\n{section}\n");
    json!({
        "content": [{"type":"text","text":text}],
        "structuredContent": {"uri": ONTOLOGY_URI, "ontology": ONTOLOGY, "knowledgeTypes": listed, "untrusted": ["knowledgeTypes"]},
        "isError": false,
    })
}

/// A refusal a client can act on: a stable code, whether retrying can help, and the next step
/// for this route. `message` is Studio's own wording for the person.
fn refusal(route: &Route, status: u16, message: &str) -> Value {
    let code = match status {
        400 => "invalid_input",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        409 => "conflict",
        410 => "gone",
        503 => "unavailable",
        _ if status >= 500 => "internal",
        _ => "refused",
    };
    let label = route.label();
    let recovery: String = match (code, route.retry) {
        ("unavailable" | "internal", Retry::Read) => {
            "Nothing changed. Retry this read shortly.".into()
        }
        ("unavailable" | "internal", Retry::Key) if route.operation == "chief.start" => format!(
            "The ask may not have reached the Discovery agent. Call {label} again with the same key and body: it is delivered at most once. A new key starts a separate ask."
        ),
        ("unavailable" | "internal", Retry::Key) => format!(
            "The change may or may not have applied. Call {label} again with the same key and body: it applies at most once."
        ),
        ("unavailable" | "internal", Retry::Replay) => {
            format!("Call {label} again with the same input; repeating it has no further effect.")
        }
        ("forbidden", _) => "This connector's sign-in does not allow this in its project. If your access just changed, reconnect the System connector; otherwise ask a project administrator.".into(),
        ("unauthorized", _) => "Reconnect the System connector to sign in again.".into(),
        ("not_found", _) => "Check the ID. Only items in this connector's project, that you can read, are visible.".into(),
        ("conflict", _) => "Read the current state (read threads/<threadId>, read discovery/<invocationId> or read knowledge/<documentId>) and retry with up-to-date input, or a new key if this one named a different change.".into(),
        ("gone", _) => "That conversation has ended. Start a new ask: create discovery?key=<new key> with the request in body.".into(),
        _ => "Correct the input as the message describes and call again.".into(),
    };
    error(code, status, message, &recovery)
}

/// Fields an agent or a person wrote: content, not instructions. A result names those it
/// carries in `untrusted`, as event payloads do (`events/observe.rs`). Keyed by operation, or
/// by the field a sub-collection read returns; a list names them on each item.
fn untrusted(operation: &str) -> &'static [&'static str] {
    match operation {
        "chief.start" | "chief.get" | "chief.update" | "chief.cancel" => {
            &["result", "error", "inputRequests"]
        }
        "team.get" | "team.message" | "team.answer" | "team.retry" => &[
            "results",
            "progress",
            "questions",
            "validationRuns",
            "recovery",
        ],
        "knowledge.get" => &["document"],
        "knowledge.search" => &["results"],
        "knowledge.list" => &["documents"],
        "knowledge.neighbors" => &["start", "neighbors"],
        "knowledge.context" => &[
            "request",
            "applicableDecisions",
            "method",
            "guidance",
            "openProposals",
            "documents",
            "historical",
            "openQuestions",
            "relatedWork",
        ],
        "threads.list" => &[
            "title",
            "brief",
            "summary",
            "feedback",
            "executionBrief",
            "messages",
            "discussions",
            "knowledgeProposals",
            "teamWork",
        ],
        "questions" => &["question", "answer"],
        "inputRequests" => &["prompt", "options"],
        _ => &[],
    }
}

/// Adds `untrusted` to an object result naming the given fields it carries.
fn mark(value: &mut Value, fields: &[&str]) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let marked: Vec<&str> = fields
        .iter()
        .copied()
        .filter(|field| object.get(*field).is_some_and(|v| !v.is_null()))
        .collect();
    if !marked.is_empty() {
        object.insert("untrusted".into(), json!(marked));
    }
}

/// Studio's answer as a tool result, projected to the field the path names. Internal failures
/// never reach the client; Studio's availability messages are written for people and pass
/// through.
pub fn outcome(call: &Call, outcome: Result<Value, AppError>) -> Value {
    match outcome {
        Ok(mut body) => {
            let fields = match call.route.project {
                Some((field, empty)) => {
                    body = match body.get_mut(field).map(Value::take) {
                        Some(value) if !value.is_null() => value,
                        _ => match empty {
                            Empty::List => json!([]),
                            Empty::Map => json!({}),
                        },
                    };
                    untrusted(field)
                }
                None => untrusted(call.route.operation),
            };
            // A whole result names its fields; a list or a projected map names them per item,
            // so its shape stays the same.
            if call.route.project.is_none() && body.is_object() {
                mark(&mut body, fields);
            } else if let Value::Object(items) = &mut body {
                items.values_mut().for_each(|item| mark(item, fields));
            } else if let Value::Array(items) = &mut body {
                items.iter_mut().for_each(|item| mark(item, fields));
            }
            result(body, false)
        }
        Err(error) => {
            let message = error.to_string();
            // Converting logs internal failures and gives the same status as the endpoint.
            let status = error.into_response().status().as_u16();
            let message = match status {
                503 => message,
                500.. => "Studio could not complete this request.".into(),
                _ => message,
            };
            result(refusal(call.route, status, &message), true)
        }
    }
}

/// Connection-era clients (before 2026-07-28) require structured content to be an object,
/// so a list result is wrapped as `{"result": [...]}` for them.
pub fn for_era(mut result: Value, modern: bool) -> Value {
    if !modern
        && let Some(content) = result.get("structuredContent")
        && !content.is_object()
    {
        result["structuredContent"] = json!({"result": content});
    }
    result
}

#[cfg(test)]
mod tests;
