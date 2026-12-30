//! Every tool a model can call, as the model receives it. A field the server always needs must
//! be `required` in the schema: told that `query` was optional, the model left it out of 45 of
//! 114 searches, and Studio refused each one.
use crate::capabilities::{Capabilities, ToolGroup, tool_catalog};
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Fields a model may leave out of every call, and what happens then. A field that is not on
/// this list or in `SOMETIMES` must be required and have no default.
///
/// Before you add one, call the tool without it on a real Studio. If the call is refused, make
/// the field required instead.
#[rustfmt::skip]
const OPTIONAL: &[(&str, &[&str], &str)] = &[
    ("ask_question", &["allowFreeform", "options", "options[].description", "options[].style", "context", "links", "teammateRouteId"], "asks this person, with free text"),
    ("close_thread", &["note", "expectedVersion"], "closes with no note and no check for a change in between"),
    ("coding session/bash", &["timeoutSeconds"], "stops after 600 seconds"),
    ("coding session/edit_file", &["replaceAll"], "replaces the one match"),
    ("coding session/glob", &["path"], "the workspace"),
    ("coding session/grep", &["path", "include"], "every file in the workspace"),
    ("coding session/read_file", &["offset", "limit"], "the first page"),
    ("coding_session", &["wait_seconds"], "returns at once"),
    ("context", &["q", "silent", "cursor"], "all threads, and events from the start"),
    ("create_prototype", &["threadId", "operationId"], "attached to this conversation only"),
    ("create_thread", &["references", "startDelivery", "readOnly", "followsFrom", "codingAgent", "separate", "projectId", "mediaIds"], "starts delivery in the current project with the member's own default"),
    ("decisions_list", &["group", "limit", "offset", "detail", "q"], "the first page of all three groups"),
    ("delivery_run", &["message", "repositories", "harness"], "continues the same round"),
    ("glob", &["limit", "path"], "the first 100 in the workspace"),
    ("goals_get", &["revision"], "the current revision"),
    ("goals_list", &["standing"], "every standing"),
    ("grep", &["context", "glob", "ignoreCase", "limit", "literal", "path"], "a pattern over the workspace"),
    ("hand_off_to_local_agent", &["note"], "hands off with the thread alone"),
    ("incident_get", &["incident"], "the incident of the message this conversation is under; with none, the answer says that it does not know which one"),
    ("incidents_list", &["projectId"], "the project of this conversation"),
    ("knowledge_context", &["seeds", "terms"], "finds guidance from the request alone"),
    ("knowledge_dream_read", &["document", "offset"], "the review batch"),
    ("knowledge_files", &["prefix", "after", "limit", "applies_to"], "the first page of every file"),
    ("knowledge_neighbors", &["limit", "depth", "rels", "direction", "revision"], "every relation, both ways, at the current revision"),
    ("media_files", &["after", "query", "mediaIds"], "the newest items"),
    ("memory_dream_propose", &["changes[](create).validUntil", "changes[](create).supersedes", "changes[](update).validUntil", "lessons[].appliesTo"], "the fact does not end and replaces nothing"),
    ("memory_remember", &["factId", "validUntil"], "a new fact that does not end"),
    ("memory_search", &["limit", "offset"], "the first page"),
    ("organization_create_project", &["unitId", "repositoryId"], "outside any unit, with no repository"),
    ("organization_create_unit", &["parentId"], "at the top level"),
    ("organization_list", &["query", "limit"], "the first units and projects"),
    ("read_file", &["limit", "offset"], "the first 2000 lines"),
    ("recent_work", &["kinds", "projectIds", "limit"], "the newest 10 threads and changes of every project"),
    ("reopen_thread", &["expectedVersion"], "no check for a change in between"),
    ("repository_submit", &["repositoryId"], "the only repository checked out; with several, the refusal names them"),
    ("research_list", &["projectId"], "the current project"),
    ("research_read", &["startLine", "lineCount"], "the first 200 lines"),
    ("research_search", &["mode", "path", "regex", "limit"], "literal text in the whole repository"),
    ("retry_thread", &["deliveryId"], "the latest delivery that can be retried"),
    ("search", &["since", "kinds", "types", "standing", "projectIds", "limit"], "no filter"),
    ("share_prototype", &["action", "ttlDays"], "creates a link for 7 days"),
    ("source_change_comment", &["projectId"], "the current project"),
    ("source_change_get", &["projectId", "includeDiff"], "the current project, with a short diff"),
    ("source_changes_list", &["projectId", "states", "limit"], "the newest 25 of the current project"),
    ("source_readiness", &["projectId"], "the current project"),
    ("source_repositories_list", &["projectId"], "the current project"),
    ("source_repositories_new", &["projectId", "name", "owner"], "the person types them on GitHub"),
    ("source_repositories_select", &["projectId"], "the current project"),
    ("team_complete", &["newTerms"], "no new names"),
    ("team_question", &["context", "links", "waitForAnswer"], "the question alone, and the delivery waits"),
    ("vocabulary_correct", &["termId", "aliases", "avoid", "avoid[].reason", "instruction", "relations", "relations[].project"], "a new term, or what the term already has"),
    ("vocabulary_dream_propose", &["operations[](createTerm).term.aliases", "operations[](createTerm).term.avoid", "operations[](createTerm).term.avoid[].reason", "operations[](createTerm).term.identity", "operations[](createTerm).term.states", "operations[](createTerm).term.represents", "operations[](reviseTerm).patch.preferred", "operations[](reviseTerm).patch.addAliases", "operations[](reviseTerm).patch.removeAliases", "operations[](reviseTerm).patch.addAvoid", "operations[](reviseTerm).patch.addAvoid[].reason", "operations[](reviseTerm).patch.definition", "operations[](reviseTerm).patch.identity", "operations[](reviseTerm).patch.states", "operations[](reviseTerm).patch.addRepresents", "operations[](relateTerms).project"], "that part of the term stays as it is"),
    ("workspace_setup_help", &["topic", "repository", "newApplication", "newApplication.name", "newApplication.environment"], "an overview, for no named repository or application"),
];

/// Fields only some calls need, with words the model must find in the field's own text, or in
/// the tool's, that say when. Without them the model learns the rule from a refusal.
const SOMETIMES: &[(&str, &str, &str)] = &[
    (
        "close_thread",
        "replacedBy",
        "Required when `reason` is `replaced`",
    ),
    ("coding_session", "operation_id", "Required for cancel"),
    ("context", "id", "Required for `kind"),
    (
        "context",
        "checkpointId",
        "Only for `kind: \"document_revision\"`",
    ),
    // Studio decides per project: a delivery thread needs one, a record thread does not.
    (
        "create_thread",
        "scopeId",
        "accepted scope document the thread must deliver",
    ),
    (
        "decisions_list",
        "snapshot",
        "needs `group` and `snapshot` too",
    ),
    ("goals_get", "id", "provide exactly one of `id` or `path`"),
    ("goals_get", "path", "provide exactly one of `id` or `path`"),
    (
        "knowledge_dream_publish",
        "changes[].before",
        "Required for repair",
    ),
    (
        "knowledge_dream_publish",
        "changes[].after",
        "Required with before",
    ),
    (
        "knowledge_files",
        "query",
        "Use search for a literal phrase",
    ),
    ("knowledge_files", "paths", "For read"),
    (
        "knowledge_files",
        "id",
        "Required for edit, move and delete",
    ),
    ("knowledge_files", "path", "Required for edit and move"),
    ("knowledge_files", "content", "Required for edit"),
    ("knowledge_files", "operation_id", "Required for save"),
    ("media_files", "mediaId", "Required for view and original"),
    (
        "memory_dream_propose",
        "changes",
        "noChange with a reason, or changes and lessons",
    ),
    (
        "memory_dream_propose",
        "lessons",
        "noChange with a reason, or changes and lessons",
    ),
    (
        "memory_dream_propose",
        "noChange",
        "noChange with a reason, or changes and lessons",
    ),
    (
        "memory_remember",
        "expectedVersion",
        "Pass factId and expectedVersion to correct",
    ),
    ("memory_remember", "sourceId", "Required for inferred"),
    ("memory_remember", "sourceVersion", "Required for inferred"),
    ("pickup_comment", "outcome", "Only for a help entry"),
    ("pickup_comment", "note", "With `handed-on` or `declined`"),
    // A delivery's own thread needs none. Chief's copy of the tool requires it.
    (
        "pickup_comment",
        "threadId",
        "A delivery sandbox's own thread needs none",
    ),
    (
        "share_prototype",
        "linkId",
        "to revoke when action is \"revoke\"",
    ),
    (
        "signals_investigate",
        "investigationId",
        "Required for query and complete",
    ),
    (
        "vocabulary_correct",
        "definition",
        "may be empty when only names change",
    ),
    (
        "vocabulary_dream_propose",
        "operations",
        "noChange with a reason, or operations",
    ),
    (
        "vocabulary_dream_propose",
        "noChange",
        "noChange with a reason, or operations",
    ),
    (
        "memory_dream_snapshot",
        "facts",
        "Only when the snapshot has `moreFacts`",
    ),
    (
        "vocabulary_dream_snapshot",
        "terms",
        "Only when the snapshot has `moreTerms`",
    ),
];

/// One tool on one surface: where it is offered, its name, description and input schema.
struct Offered {
    surface: &'static str,
    name: String,
    description: String,
    schema: Value,
}

fn session(dream: Option<&str>) -> SessionAuthContext {
    SessionAuthContext {
        authenticator: "studio-service".into(),
        principal_type: "service".into(),
        principal_id: "studio".into(),
        subject: None,
        issuer: None,
        attributes: dream
            .map(|run| {
                (
                    "studio_dream_run".to_owned(),
                    AuthAttributeValue::One(run.into()),
                )
            })
            .into_iter()
            .collect(),
    }
}

fn offered() -> Vec<Offered> {
    let groups = || {
        Capabilities::new([
            ToolGroup::Orientation,
            ToolGroup::Organization,
            ToolGroup::Goals,
            ToolGroup::Artifacts,
            ToolGroup::Research,
            ToolGroup::Collaboration,
            ToolGroup::Delivery,
            ToolGroup::Releases,
            ToolGroup::Signals,
            ToolGroup::Skills,
            ToolGroup::Connections,
        ])
    };
    let mut out = Vec::new();
    for (surface, dream, thread) in [
        ("chief", None, false),
        ("delivery", None, true),
        ("knowledge review", Some("knowledge"), false),
        ("memory run", Some("memory"), false),
        ("vocabulary run", Some("vocabulary"), false),
    ] {
        let adam::DynamicToolResult::Map(tools) =
            tool_catalog(&session(dream), groups(), None, thread).unwrap()
        else {
            panic!("a catalog is a map of tools");
        };
        out.extend(tools.into_iter().map(|(name, tool)| Offered {
            surface,
            name,
            description: tool.description.clone(),
            schema: Value::Object(tool.input_schema.clone()),
        }));
    }
    for (name, tool) in [
        ("glob", adam::tools::glob()),
        ("grep", adam::tools::grep()),
        ("read_file", adam::tools::read_file()),
        ("write_file", adam::tools::write_file()),
        (
            "ask_question",
            crate::channels::outreach::ask_question_definition(),
        ),
    ] {
        out.push(Offered {
            surface: "adam",
            name: name.into(),
            description: tool.description.clone(),
            schema: Value::Object(tool.input_schema.clone()),
        });
    }
    let adam::Export::Tool(bash) = crate::command_journal::bash() else {
        panic!("bash is a tool");
    };
    out.push(Offered {
        surface: "adam",
        name: "bash".into(),
        description: bash.description.clone(),
        schema: Value::Object(bash.input_schema.clone()),
    });
    out.extend(
        crate::native_coding::tools::specs()
            .into_iter()
            .map(|spec| {
                let spec = serde_json::to_value(spec).unwrap();
                Offered {
                    surface: "coding session",
                    name: spec["name"].as_str().unwrap_or_default().into(),
                    description: spec["description"].as_str().unwrap_or_default().into(),
                    schema: spec["input_schema"].clone(),
                }
            }),
    );
    out
}

#[test]
fn dump() {
    let Some(path) = std::env::var_os("TOOL_SCHEMA_DUMP") else {
        return;
    };
    let mut all: BTreeMap<String, Value> = BTreeMap::new();
    for tool in offered() {
        all.insert(
            format!("{}/{}", tool.surface, tool.name),
            json!({"description": tool.description, "schema": tool.schema}),
        );
    }
    std::fs::write(path, serde_json::to_string_pretty(&all).unwrap()).unwrap();
}

/// Fields that may carry `maxLength`. The model's provider stops writing at that length, so the
/// call succeeds with a text cut in the middle of a sentence. Say the limit in the field's text
/// instead: the server refuses a longer one, and the model shortens it.
const CUT_AT_THE_LIMIT: &[(&str, &str)] = &[
    // Adam checks a question by its schema alone, so nothing else would refuse a long one.
    ("ask_question", "context"),
    ("ask_question", "links[].label"),
    ("ask_question", "links[].url"),
    ("ask_question", "options[].label"),
    ("ask_question", "prompt"),
    // A phrase to look for, or a name: far shorter in practice.
    ("media_files", "query"),
    ("organization_list", "query"),
    ("team_complete", "newTerms[].name"),
];

impl Offered {
    /// Its name in the lists above. The coding session has its own `bash`, `grep` and others.
    fn listed_as(&self) -> String {
        match self.surface {
            "coding session" => format!("{}/{}", self.surface, self.name),
            _ => self.name.clone(),
        }
    }
}

/// A field the schema lets a model leave out, at any depth: `changes[](create).validUntil` is
/// inside the items of `changes` whose tag is `create`.
struct Loose {
    path: String,
    description: String,
    /// Required, but with a default or a null that tells the model the opposite.
    contradicted: bool,
}

fn loose(root: &Value, schema: &Value, path: &str, open: &[&str], out: &mut Vec<Loose>) {
    if let Some(name) = schema["$ref"].as_str().and_then(|r| r.rsplit('/').next()) {
        if !open.contains(&name) {
            let open = [open, &[name]].concat();
            loose(root, &root["$defs"][name], path, &open, out);
        }
        return;
    }
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for (name, field) in schema["properties"].as_object().into_iter().flatten() {
        let path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}")
        };
        let contradicted = required.contains(name.as_str());
        let nullable = field["type"]
            .as_array()
            .is_some_and(|types| types.contains(&json!("null")));
        if !contradicted || nullable || field.get("default").is_some() {
            out.push(Loose {
                path: path.clone(),
                description: field["description"].as_str().unwrap_or_default().into(),
                contradicted,
            });
        }
        loose(root, field, &path, open, out);
    }
    if let Some(items) = schema.get("items") {
        loose(root, items, &format!("{path}[]"), open, out);
    }
    for variants in ["oneOf", "anyOf", "allOf"] {
        for variant in schema[variants].as_array().into_iter().flatten() {
            let tag = variant["properties"]
                .as_object()
                .into_iter()
                .flatten()
                .find_map(|(_, field)| field["const"].as_str());
            let path = tag.map_or(path.to_owned(), |tag| format!("{path}({tag})"));
            loose(root, variant, &path, open, out);
        }
    }
}

/// The paths of the texts this schema limits.
fn limited(root: &Value, schema: &Value, path: &str, out: &mut BTreeSet<String>) {
    if let Some(name) = schema["$ref"].as_str().and_then(|r| r.rsplit('/').next()) {
        return limited(root, &root["$defs"][name], path, out);
    }
    if schema.get("maxLength").is_some() {
        out.insert(path.into());
    }
    for (name, field) in schema["properties"].as_object().into_iter().flatten() {
        let separator = if path.is_empty() { "" } else { "." };
        limited(root, field, &format!("{path}{separator}{name}"), out);
    }
    if let Some(items) = schema.get("items") {
        limited(root, items, &format!("{path}[]"), out);
    }
    for variants in ["oneOf", "anyOf", "allOf"] {
        for variant in schema[variants].as_array().into_iter().flatten() {
            limited(root, variant, path, out);
        }
    }
}

#[test]
fn a_text_people_or_agents_read_is_never_cut_at_a_limit() {
    for tool in offered() {
        let mut paths = BTreeSet::new();
        limited(&tool.schema, &tool.schema, "", &mut paths);
        for path in paths {
            let entry = (tool.name.as_str(), path.as_str());
            assert!(
                CUT_AT_THE_LIMIT.contains(&entry),
                "{}.{path} has maxLength: say the limit in its description instead",
                tool.name
            );
        }
    }
}

/// What is wrong with these tools, one line each.
fn complaints(tools: &[Offered]) -> Vec<String> {
    let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut found = BTreeSet::new();
    for tool in tools {
        let name = tool.listed_as();
        let mut fields = Vec::new();
        loose(&tool.schema, &tool.schema, "", &[], &mut fields);
        let texts: Vec<&str> = std::iter::once(tool.description.as_str())
            .chain(fields.iter().map(|field| field.description.as_str()))
            .collect();
        for field in &fields {
            let path = &field.path;
            if field.contradicted {
                found.insert(format!(
                    "{name}.{path} is required but has a default or allows null"
                ));
                continue;
            }
            if OPTIONAL
                .iter()
                .any(|(tool, fields, _)| *tool == name && fields.contains(&path.as_str()))
            {
                continue;
            }
            match SOMETIMES
                .iter()
                .find(|(tool, field, _)| *tool == name && field == path)
            {
                None => {
                    found.insert(format!(
                        "{name}.{path} is optional. If the server refuses a call without it, \
                         make it required. If not, add it to OPTIONAL with what happens then"
                    ));
                }
                Some((_, _, says)) if !texts.iter().any(|text| flat(text).contains(says)) => {
                    found.insert(format!(
                        "{name}.{path} is needed by some calls, and nothing tells the model \
                         which: expected \"{says}\""
                    ));
                }
                Some(_) => {}
            }
        }
    }
    found.into_iter().collect()
}

#[test]
fn every_field_a_tool_always_needs_is_required() {
    let found = complaints(&offered());
    assert!(found.is_empty(), "\n{}\n", found.join("\n"));
}

/// An exception that no longer matches a field would hide the next one with that name.
#[test]
fn every_exception_still_names_an_optional_field() {
    let mut live = BTreeSet::new();
    for tool in offered() {
        let mut fields = Vec::new();
        loose(&tool.schema, &tool.schema, "", &[], &mut fields);
        let name = tool.listed_as();
        live.extend(fields.into_iter().map(|field| (name.clone(), field.path)));
    }
    let mut listed = BTreeSet::new();
    let entries = OPTIONAL
        .iter()
        .flat_map(|(tool, fields, _)| fields.iter().map(move |field| (*tool, *field)))
        .chain(SOMETIMES.iter().map(|(tool, field, _)| (*tool, *field)));
    for (tool, field) in entries {
        let entry = (tool.to_owned(), field.to_owned());
        assert!(live.contains(&entry), "{tool}.{field} is not optional now");
        assert!(listed.insert(entry), "{tool}.{field} is listed twice");
    }
}

/// The schema that started this: Chief's search as it was offered while Studio refused every
/// search without words.
#[test]
fn the_old_search_schema_fails() {
    let old = |query: Value, required: Value| Offered {
        surface: "chief",
        name: "search".into(),
        description: "Search across projects.".into(),
        schema: json!({"type": "object", "required": required, "properties": {"query": query}}),
    };
    let text = json!({"type": "string", "description": "Optional when `since` is given."});
    let mut with_default = text.clone();
    with_default["default"] = json!("");
    for (query, required) in [
        (text.clone(), json!([])),
        (with_default.clone(), json!([])),
        (with_default, json!(["query"])),
        (json!({"type": ["string", "null"]}), json!(["query"])),
    ] {
        let found = complaints(&[old(query, required)]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("search.query is "), "{found:?}");
    }
    assert!(complaints(&[old(text, json!(["query"]))]).is_empty());
}
