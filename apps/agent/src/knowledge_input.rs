//! What a model may pass to `knowledge_files`, before the strict [`Input`] reads it.
//!
//! One flat list of fields serves thirteen actions, so a model mixes them up. `Input` refuses
//! the first field that does not belong and names only that one: one answer took nine calls.
//! Here a read forgives what cannot change its result, and every other wrong call is answered
//! once, with all that is wrong. An action that writes or deletes forgives nothing.
//!
//! [`Input`]: crate::knowledge_files::Input
use serde_json::{Map, Value};

struct Action {
    name: &'static str,
    /// Changes nothing, so harmless near misses are accepted.
    reads: bool,
    needs: &'static [&'static str],
    takes: &'static [&'static str],
    /// Fields of other actions that cannot change what this read returns.
    spare: &'static [&'static str],
    /// A document ID stays a placeholder: `edit` with a new ID creates a file.
    example: &'static str,
}

/// Every field of the tool. Any other name is the model's own.
const FIELDS: [&str; 10] = [
    "action",
    "query",
    "prefix",
    "after",
    "limit",
    "paths",
    "applies_to",
    "id",
    "path",
    "content",
];
const OPERATION: &str = "operation_id";

/// Names files exactly, so filters and page sizes add nothing.
const READ: Action = Action {
    name: "read",
    reads: true,
    needs: &["paths"],
    takes: &[],
    spare: &["query", "prefix", "after", "limit", "applies_to", OPERATION],
    example: r#"{"action":"read","paths":["decisions/routing.md"]}"#,
};
const LIST: Action = Action {
    name: "list",
    reads: true,
    needs: &[],
    takes: &["prefix", "after", "limit"],
    spare: &[OPERATION],
    example: r#"{"action":"list","prefix":"decisions/"}"#,
};
/// `search`, `grep` and `glob` have a page size of their own.
const fn find(name: &'static str, example: &'static str) -> Action {
    Action {
        name,
        reads: true,
        needs: &["query"],
        takes: &["prefix", "after"],
        spare: &["limit", OPERATION],
        example,
    }
}
const fn write(
    name: &'static str,
    needs: &'static [&'static str],
    example: &'static str,
) -> Action {
    Action {
        name,
        reads: false,
        needs,
        takes: &[],
        spare: &[],
        example,
    }
}
const ACTIONS: [Action; 13] = [
    READ,
    LIST,
    find(
        "search",
        r#"{"action":"search","query":"release notes","prefix":"decisions/"}"#,
    ),
    find("grep", r#"{"action":"grep","query":"^# Release"}"#),
    find("glob", r#"{"action":"glob","query":"decisions/*release*"}"#),
    Action {
        name: "accepted",
        reads: true,
        needs: &[],
        takes: &["applies_to"],
        spare: &["limit", OPERATION],
        example: r#"{"action":"accepted","applies_to":"releases"}"#,
    },
    write(
        "edit",
        &["id", "path", "content"],
        r#"{"action":"edit","id":"<document ID>","path":"notes/routing.md","content":"<the whole file>"}"#,
    ),
    write(
        "move",
        &["id", "path"],
        r#"{"action":"move","id":"<document ID>","path":"notes/routing.md"}"#,
    ),
    write(
        "delete",
        &["id"],
        r#"{"action":"delete","id":"<document ID>"}"#,
    ),
    write(
        "save",
        &[OPERATION],
        r#"{"action":"save","operation_id":"<your own name for this save>"}"#,
    ),
    write(
        "checkpoint",
        &[OPERATION],
        r#"{"action":"checkpoint","operation_id":"<your own name for this publication>"}"#,
    ),
    write("reconcile", &[], r#"{"action":"reconcile"}"#),
    write("suspend", &[], r#"{"action":"suspend"}"#),
];

impl Action {
    fn has(&self, field: &str) -> bool {
        self.needs.contains(&field) || self.takes.contains(&field)
    }

    /// `query, and optionally prefix, after`.
    fn fields(&self) -> String {
        match (self.needs, self.takes) {
            ([], []) => "no other field".into(),
            ([], takes) => format!("optionally {}", takes.join(", ")),
            (needs, []) => needs.join(", "),
            (needs, takes) => format!("{}, and optionally {}", needs.join(", "), takes.join(", ")),
        }
    }
}

/// The fields of every action, for the tool's description.
pub(crate) fn fields_by_action() -> String {
    let actions = ACTIONS
        .iter()
        .map(|action| format!("{}: {}.", action.name, action.fields()));
    format!(
        "Pass only the fields of the action you choose. {}",
        actions.collect::<Vec<_>>().join(" ")
    )
}

/// The input as [`Input`](crate::knowledge_files::Input) takes it, or everything that is
/// wrong with it.
pub(crate) fn repair(input: Value) -> anyhow::Result<Value> {
    let Value::Object(mut fields) = input else {
        return Err(refusal("Pass an object with an action. ", None));
    };
    let Some(action) = fields
        .get("action")
        .and_then(Value::as_str)
        .and_then(|name| ACTIONS.iter().find(|action| action.name == name))
    else {
        let wrong = match fields.get("action") {
            None | Some(Value::Null) => "`action` is missing. ",
            Some(_) => "`action` is not one of this tool's actions. ",
        };
        return Err(refusal(wrong, None));
    };
    let mut forgiven = Vec::new();
    if action.reads {
        // A model fills fields it does not need with nothing.
        fields.retain(|name, value| {
            let keep = !known(name) || !empty(value);
            if !keep {
                forgiven.push(name.clone());
            }
            keep
        });
        if action.has("paths") {
            name_files(&mut fields, &mut forgiven);
        }
    }
    let mut wrong: Vec<String> = action
        .needs
        .iter()
        .filter(|field| !fields.contains_key(**field))
        .map(|field| format!("`{field}` is missing"))
        .collect();
    let mut spare = Vec::new();
    for (name, value) in &fields {
        if name == "action" {
            continue;
        }
        if action.has(name) {
            wrong.extend(problem(action, name, value).map(|what| format!("`{name}` {what}")));
        } else if action.spare.contains(&name.as_str()) {
            spare.push(name.clone());
        } else {
            wrong.push(foreign(action, name));
        }
    }
    if !wrong.is_empty() {
        wrong.extend(spare.iter().map(|name| foreign(action, name)));
        wrong.truncate(FIELDS.len());
        return Err(refusal(&format!("{}. ", wrong.join("; ")), Some(action)));
    }
    fields.retain(|name, _| !spare.contains(name));
    forgiven.extend(spare);
    if !forgiven.is_empty() {
        tracing::info!(
            action = action.name,
            fields = forgiven.join(","),
            "knowledge files: read on past fields this action does not take"
        );
    }
    Ok(Value::Object(fields))
}

fn known(name: &str) -> bool {
    FIELDS.contains(&name) || name == OPERATION
}

fn empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

/// `path` and `id` name a file as `paths` does, and one text is a list of one. A value that
/// is no text stays where it is, and is refused there.
fn name_files(fields: &mut Map<String, Value>, forgiven: &mut Vec<String>) {
    let mut paths: Vec<Value> = Vec::new();
    for name in ["paths", "path", "id"] {
        let named = match fields.get(name) {
            Some(Value::String(one)) => vec![Value::String(one.clone())],
            Some(Value::Array(many)) if many.iter().all(Value::is_string) => many.clone(),
            _ => continue,
        };
        if name != "paths" || fields[name].is_string() {
            forgiven.push(name.to_owned());
        }
        fields.remove(name);
        for path in named {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    // A wrong `paths` is still there to be refused: the others must not hide it.
    if !paths.is_empty() && !fields.contains_key("paths") {
        fields.insert("paths".into(), Value::Array(paths));
    }
}

/// What is wrong with the value of a field this action has.
fn problem(action: &Action, name: &str, value: &Value) -> Option<&'static str> {
    let text = value.as_str();
    match name {
        "paths" => {
            let texts = |items: &Vec<Value>| items.iter().all(Value::is_string);
            (!value.as_array().is_some_and(texts)).then_some("must be a list of paths or file IDs")
        }
        "limit" => (value.as_u64().is_none()).then_some("must be a whole number from 1 to 200"),
        "id" if !action.reads => text
            .is_none_or(|id| id.parse::<uuid::Uuid>().is_err())
            .then_some("must be a file ID, a UUID, as search or list returns it"),
        _ => text.is_none().then_some("must be text"),
    }
}

/// A field this action does not have, with where the model may have wanted to put it.
fn foreign(action: &Action, name: &str) -> String {
    // The model made this name up: repeat it only when it is a plain one.
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !known(name) && (name.len() > 40 || !name.chars().all(plain)) {
        return "one field is not known".into();
    }
    let instead = match name {
        "path" | "paths" | "id" if action.takes.contains(&"prefix") => {
            " (pass a folder as `prefix`, or use read for named files)"
        }
        _ => "",
    };
    format!("`{name}` is not a field of {}{instead}", action.name)
}

/// Keeps the kind of a refused input, so telemetry counts it as `tool_input_invalid`.
fn refusal(wrong: &str, action: Option<&Action>) -> anyhow::Error {
    let right = match action {
        Some(action) => format!(
            "{} takes {}. Example: {}",
            action.name,
            action.fields(),
            action.example
        ),
        None => format!("{} Example: {}", fields_by_action(), READ.example),
    };
    let text = format!("Nothing was read or changed. {wrong}{right}");
    <serde_json::Error as serde::de::Error>::custom(text).into()
}

#[cfg(test)]
#[path = "knowledge_input_tests.rs"]
mod tests;
