use super::{
    MAX_UPDATE, load_in_tx, org, project, project_in_transaction, write_update_in_transaction,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use uuid::Uuid;
use yrs::sync::{Message, SyncMessage};
use yrs::types::text::YChange;
use yrs::updates::encoder::Encode;
use yrs::{Out, ReadTxn, Text, Transact, XmlFragment, XmlOut, XmlTextRef};

/// Conservative agent editing: require a current sequence and one unique text match.
/// The CRDT delta deletes only observed characters, preserving concurrent unseen inserts.
pub async fn apply_text_edit(
    state: &AppState,
    actor: Uuid,
    document: Uuid,
    expected_sequence: i64,
    find: &str,
    replacement: &str,
) -> AppResult<Value> {
    apply_text_edit_inner(
        state,
        actor,
        document,
        expected_sequence,
        find,
        replacement,
        None,
    )
    .await?;
    project(state, actor, document).await
}

/// Commit the CRDT delta and its replay receipt in the same transaction.
#[allow(clippy::too_many_arguments)]
pub async fn apply_text_edit_operation(
    state: &AppState,
    actor: Uuid,
    document: Uuid,
    expected_sequence: i64,
    find: &str,
    replacement: &str,
    operation: &str,
) -> AppResult<Value> {
    apply_text_edit_inner(
        state,
        actor,
        document,
        expected_sequence,
        find,
        replacement,
        Some(operation),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn apply_text_edit_inner(
    state: &AppState,
    actor: Uuid,
    document: Uuid,
    expected_sequence: i64,
    find: &str,
    replacement: &str,
    operation: Option<&str>,
) -> AppResult<Value> {
    if find.is_empty() || find.len() > 65536 || replacement.len() > MAX_UPDATE {
        return Err(AppError::Invalid(
            "Provide a bounded nonempty text match and replacement.".into(),
        ));
    }
    let org = org(&state.pool, document).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, document, "read")
        .await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, document, "edit")
        .await?;
    if let Some(operation) = operation {
        let request = serde_json::json!({"documentId":document,"expectedSequence":expected_sequence,"find":find,"replacement":replacement});
        if let Some(result) = crate::workspace::claim_operation(
            &mut tx,
            org,
            actor,
            operation,
            "document_text_edit",
            &request,
        )
        .await?
        {
            tx.commit().await?;
            return Ok(result);
        }
    }
    let (doc, sequence) = load_in_tx(&mut tx, document, true).await?;
    if sequence != expected_sequence {
        return Err(AppError::Conflict(
            "The document changed. Read it again before editing.".into(),
        ));
    }
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(document)
        .fetch_one(&mut *tx)
        .await?;
    let fragment = doc.get_or_insert_xml_fragment("default");
    let matches = {
        let read = doc.transact();
        let mut matches = Vec::new();
        find_matches(&fragment, &read, find, &mut matches, 0);
        matches
    };
    if matches.len() != 1 {
        return Err(AppError::Conflict(
            "The text must match exactly one location in the document.".into(),
        ));
    }
    let (text, index) = matches.into_iter().next().unwrap();
    let update = {
        let mut edit = doc.transact_mut();
        text.remove_range(&mut edit, index, find.encode_utf16().count() as u32);
        text.insert(&mut edit, index, replacement);
        edit.encode_update_v1()
    };
    let (_, changed) = write_update_in_transaction(
        state,
        &mut tx,
        actor,
        org,
        document,
        &update,
        Some(version),
        false,
    )
    .await?;
    let result = project_in_transaction(&mut tx, document).await?;
    if let Some(operation) = operation {
        crate::workspace::finish_operation(&mut tx, org, actor, operation, &result).await?;
    }
    tx.commit().await?;
    if changed {
        state
            .documents
            .broadcast(
                document,
                Message::Sync(SyncMessage::Update(update)).encode_v1(),
            )
            .await;
    }
    Ok(result)
}
fn find_matches<F: XmlFragment, T: ReadTxn>(
    fragment: &F,
    txn: &T,
    find: &str,
    out: &mut Vec<(XmlTextRef, u32)>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    for child in fragment.children(txn) {
        match child {
            XmlOut::Element(element) => find_matches(&element, txn, find, out, depth + 1),
            XmlOut::Fragment(fragment) => find_matches(&fragment, txn, find, out, depth + 1),
            XmlOut::Text(text) => {
                let plain: String = text
                    .diff(txn, YChange::identity)
                    .into_iter()
                    .filter_map(|part| match part.insert {
                        Out::Any(yrs::Any::String(s)) => Some(s.to_string()),
                        _ => None,
                    })
                    .collect();
                for (index, _) in plain.match_indices(find) {
                    out.push((text.clone(), plain[..index].encode_utf16().count() as u32));
                }
            }
        }
    }
}
