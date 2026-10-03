use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use yrs::types::text::YChange;
use yrs::updates::decoder::Decode;
use yrs::{
    Any, Doc, Out, ReadTxn, Text, Transact, Xml, XmlElementPrelim, XmlElementRef, XmlFragment,
    XmlFragmentRef, XmlOut, XmlTextPrelim,
};

pub fn plain_document(body: &str) -> Value {
    json!({"type":"doc","content":body.split('\n').map(|text| if text.is_empty() {json!({"type":"paragraph"})} else {json!({"type":"paragraph","content":[{"type":"text","text":text}]})}).collect::<Vec<_>>()})
}

pub fn initial_snapshot(document: &Value) -> AppResult<Vec<u8>> {
    validate_document(document)?;
    let doc = Doc::with_options(yrs::Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..Default::default()
    });
    let fragment = doc.get_or_insert_xml_fragment("default");
    let mut txn = doc.transact_mut();
    insert_children(&fragment, &mut txn, document, 0)?;
    Ok(txn.encode_state_as_update_v1(&yrs::StateVector::default()))
}

pub fn validate_document(document: &Value) -> AppResult<()> {
    if document.get("type").and_then(Value::as_str) != Some("doc") {
        return Err(AppError::Invalid("Expected a document root.".into()));
    }
    validate_node(document, 0)
}
fn validate_node(node: &Value, depth: usize) -> AppResult<()> {
    const TYPES: &[&str] = &[
        "doc",
        "text",
        "paragraph",
        "heading",
        "bulletList",
        "orderedList",
        "listItem",
        "taskList",
        "taskItem",
        "blockquote",
        "codeBlock",
        "hardBreak",
        "horizontalRule",
        "table",
        "tableRow",
        "tableHeader",
        "tableCell",
    ];
    if depth > 32
        || !node
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|s| TYPES.contains(&s))
    {
        return Err(AppError::Invalid("Unsupported document structure.".into()));
    }
    if let Some(marks) = node.get("marks").and_then(Value::as_array) {
        for mark in marks {
            let kind = mark.get("type").and_then(Value::as_str).unwrap_or("");
            if !["bold", "italic", "underline", "strike", "code", "link"].contains(&kind) {
                return Err(AppError::Invalid("Unsupported document formatting.".into()));
            }
            if kind == "link" {
                let href = mark["attrs"]["href"].as_str().unwrap_or("");
                let parsed = url::Url::parse(href)
                    .map_err(|_| AppError::Invalid("Invalid document link.".into()))?;
                if !["http", "https", "mailto"].contains(&parsed.scheme())
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                {
                    return Err(AppError::Invalid("Invalid document link.".into()));
                }
            }
        }
    }
    if let Some(children) = node.get("content").and_then(Value::as_array) {
        for child in children {
            validate_node(child, depth + 1)?
        }
    }
    Ok(())
}

fn insert_children<F: XmlFragment>(
    parent: &F,
    txn: &mut yrs::TransactionMut,
    node: &Value,
    depth: usize,
) -> AppResult<()> {
    if depth > 32 {
        return Err(AppError::Invalid("Document is too deeply nested.".into()));
    }
    if let Some(children) = node.get("content").and_then(Value::as_array) {
        for child in children {
            let kind = child
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| AppError::Invalid("Document node requires a type.".into()))?;
            if kind == "text" {
                let text = parent.push_back(txn, XmlTextPrelim::new(""));
                let attrs = child.get("marks").and_then(Value::as_array).map(|marks| {
                    marks
                        .iter()
                        .filter_map(|mark| {
                            let name = mark.get("type")?.as_str()?;
                            let value = mark.get("attrs").cloned().unwrap_or_else(|| json!({}));
                            Some((
                                name.into(),
                                Any::from_json(&value.to_string()).unwrap_or(Any::Null),
                            ))
                        })
                        .collect()
                });
                text.insert_with_attributes(
                    txn,
                    0,
                    child.get("text").and_then(Value::as_str).unwrap_or(""),
                    attrs.unwrap_or_default(),
                );
            } else {
                let element: XmlElementRef = parent.push_back(txn, XmlElementPrelim::empty(kind));
                if let Some(attrs) = child.get("attrs").and_then(Value::as_object) {
                    for (key, value) in attrs {
                        element.insert_attribute(
                            txn,
                            key.as_str(),
                            Any::from_json(&value.to_string()).map_err(|_| {
                                AppError::Invalid("Invalid document attributes.".into())
                            })?,
                        );
                    }
                }
                insert_children(&element, txn, child, depth + 1)?;
            }
        }
    }
    Ok(())
}

pub fn load(snapshot: &[u8], updates: &[Vec<u8>]) -> AppResult<Doc> {
    let doc = Doc::with_options(yrs::Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..Default::default()
    });
    {
        let mut txn = doc.transact_mut();
        for bytes in std::iter::once(snapshot).chain(updates.iter().map(Vec::as_slice)) {
            let update = yrs::Update::decode_v1(bytes)
                .map_err(|_| AppError::Invalid("Invalid collaborative document update.".into()))?;
            txn.apply_update(update).map_err(|_| {
                AppError::Invalid("Collaborative update could not be applied.".into())
            })?;
        }
    }
    Ok(doc)
}

pub fn projection(doc: &Doc) -> (Value, String) {
    let fragment: XmlFragmentRef = doc.get_or_insert_xml_fragment("default");
    let txn = doc.transact();
    let content = children_json(&fragment, &txn, 0);
    let document = json!({"type":"doc","content":content});
    let mut blocks = Vec::new();
    collect_text(&document, &mut blocks);
    (document, blocks.join("\n"))
}

fn any_json(value: &Any) -> Value {
    let mut s = String::new();
    value.to_json(&mut s);
    serde_json::from_str(&s).unwrap_or(Value::Null)
}

fn children_json<F: XmlFragment, T: ReadTxn>(parent: &F, txn: &T, depth: usize) -> Vec<Value> {
    if depth > 64 {
        return Vec::new();
    }
    parent
        .children(txn)
        .flat_map(|child| match child {
            XmlOut::Element(element) => {
                let attrs: serde_json::Map<String, Value> = element
                    .attributes(txn)
                    .map(|(key, value)| {
                        (
                            key.to_string(),
                            match value {
                                Out::Any(any) => any_json(&any),
                                _ => Value::Null,
                            },
                        )
                    })
                    .collect();
                let mut node = json!({"type":element.tag().as_ref()});
                if !attrs.is_empty() {
                    node["attrs"] = Value::Object(attrs);
                }
                let content = children_json(&element, txn, depth + 1);
                if !content.is_empty() {
                    node["content"] = json!(content);
                }
                vec![node]
            }
            XmlOut::Text(text) => text
                .diff(txn, YChange::identity)
                .into_iter()
                .filter_map(|part| {
                    let Out::Any(Any::String(s)) = part.insert else {
                        return None;
                    };
                    let mut node = json!({"type":"text","text":s.as_ref()});
                    if let Some(attrs) = part.attributes {
                        let marks: Vec<Value> = attrs
                            .iter()
                            .filter(|(_, value)| !matches!(value, Any::Null))
                            .map(
                                |(key, value)| json!({"type":key.as_ref(),"attrs":any_json(value)}),
                            )
                            .collect();
                        if !marks.is_empty() {
                            node["marks"] = json!(marks);
                        }
                    }
                    Some(node)
                })
                .collect(),
            XmlOut::Fragment(fragment) => children_json(&fragment, txn, depth + 1),
        })
        .collect()
}

fn collect_text(node: &Value, out: &mut Vec<String>) {
    if let Some(content) = node.get("content").and_then(Value::as_array) {
        let text: String = content
            .iter()
            .filter_map(|child| child.get("text").and_then(Value::as_str))
            .collect();
        if !text.is_empty() {
            out.push(text);
        }
        for child in content
            .iter()
            .filter(|child| child.get("type").and_then(Value::as_str) != Some("text"))
        {
            collect_text(child, out);
        }
    }
}
