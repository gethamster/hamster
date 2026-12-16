//! Remaining work others can claim (decision "Agents help each other's threads", phase 3,
//! item 12).
//!
//! A thread's "more coming" line may be a short list: each line that starts with `- `, `* ` or
//! a number is one item of work that is left. Anyone who can comment on the thread can claim
//! an item. A claim is a `comment` whose data says `kind: claim` and names the item, so it
//! sits on the timeline and reaches followers through the events that exist, as a help entry
//! does. A change raised for an item names it ([`named`]).
//!
//! Nothing is stored beyond what exists: the list is read from the close-out's own line, and
//! an item's claim is the first claim comment that names its words. The owner can rewrite the
//! line; a claim holds while an item with the same words is on it. A claim blocks nothing: it
//! says who is on an item, so two people do not build it twice.
//!
//! A thread whose line is not a list, or that has no "more coming" line, is unchanged: every
//! field this module adds is absent then.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// The `kind` of a claim, in the comment's data and on the comment route.
pub const KIND: &str = "claim";
/// The most items a list holds. A longer list is a plan, not a line; the rest is left unread.
pub const ITEMS_MAX: usize = 10;

/// The items of a "more coming" line: its lines that start with `- `, `* ` or a number
/// (`1. ` or `1) `), in order, without the marker. A line that is not a list has none.
pub fn items(line: &str) -> Vec<String> {
    line.lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| {
                    let digits = line.chars().take_while(char::is_ascii_digit).count();
                    let rest = &line[digits..];
                    (1..=2)
                        .contains(&digits)
                        .then(|| rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")))
                        .flatten()
                })?;
            let text = rest.trim();
            (!text.is_empty()).then(|| text.to_owned())
        })
        .take(ITEMS_MAX)
        .collect()
}

/// An item's words as two records of it are compared: case and spacing do not matter.
fn same(a: &str, b: &str) -> bool {
    let fold = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    fold(a) == fold(b)
}

/// Who claimed an item, and with which entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub member: Uuid,
    pub name: Option<String>,
    pub at: chrono::DateTime<chrono::Utc>,
    pub entry: Uuid,
}

/// One item of the list, its claim, and the change raised for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub n: usize,
    pub text: String,
    pub claim: Option<Claim>,
    /// The newest change raised for the item: its id, title and state.
    pub change: Option<Value>,
}

impl Item {
    pub fn json(&self) -> Value {
        json!({
            "item": self.n,
            "text": self.text,
            "claimedBy": self.claim.as_ref().map(|claim| json!({"memberId": claim.member, "name": claim.name})),
            "claimedAt": self.claim.as_ref().map(|claim| claim.at),
            "claimEntryId": self.claim.as_ref().map(|claim| claim.entry),
            "change": self.change,
        })
    }
}

/// A thread's list of remaining work.
#[derive(Clone, Debug, PartialEq)]
pub struct List {
    pub line: String,
    pub items: Vec<Item>,
}

impl List {
    pub fn json(&self) -> Value {
        json!({
            "line": self.line,
            "items": self.items.iter().map(Item::json).collect::<Vec<_>>(),
            "claim": "Anyone who can comment on the thread can claim an item: create threads/<threadId>/comments?key=<key>&kind=claim&item=<n>, with one line on what you will do as body. Raise the change for it with &item=<n>, so the change names the item.",
        })
    }
}

/// The thread's list of remaining work with each item's claim and change, or `None` when its
/// "more coming" line is not a list or it has none.
pub async fn list(conn: &mut PgConnection, org: Uuid, thread: Uuid) -> AppResult<Option<List>> {
    let line: Option<String> = sqlx::query_scalar(
        "SELECT reason FROM thread_closeouts WHERE thread_id=$1 AND kind='more_coming'",
    )
    .bind(thread)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let Some(line) = line else {
        return Ok(None);
    };
    let texts = items(&line);
    if texts.is_empty() {
        return Ok(None);
    }
    type ClaimRow = (
        Uuid,
        Option<Uuid>,
        Option<String>,
        chrono::DateTime<chrono::Utc>,
        Option<String>,
    );
    let claims: Vec<ClaimRow> = sqlx::query_as(
        "SELECT a.id,a.actor_id,u.name,a.created_at,a.data->'item'->>'text' FROM thread_activity a \
         LEFT JOIN users u ON u.id=a.actor_id \
         WHERE a.org_id=$1 AND a.thread_id=$2 AND a.kind='comment' AND a.data->>'kind'='claim' \
         ORDER BY a.created_at,a.id",
    )
    .bind(org)
    .bind(thread)
    .fetch_all(&mut *conn)
    .await?;
    // The entries of changes that name an item (`named`), newest first, with title and state.
    type ChangeRow = (String, Option<String>, Option<String>, Option<String>);
    let changes: Vec<ChangeRow> = sqlx::query_as(
        "SELECT a.subject_id,a.data->'item'->>'text',a.data->>'title',s.state \
         FROM thread_activity a LEFT JOIN source_submissions s ON 'submission:'||s.id::text=a.subject_id \
         WHERE a.org_id=$1 AND a.thread_id=$2 AND a.kind='change' AND a.subject_kind='change' AND a.data ? 'item' \
         ORDER BY a.created_at DESC,a.id DESC",
    )
    .bind(org)
    .bind(thread)
    .fetch_all(&mut *conn)
    .await?;
    let items = texts
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            // The first claim on an item is the claim.
            let claim = claims
                .iter()
                .find_map(|(entry, member, name, at, claimed)| {
                    (claimed
                        .as_deref()
                        .is_some_and(|claimed| same(claimed, &text)))
                    .then_some((*member)?)
                    .map(|member| Claim {
                        member,
                        name: name.clone(),
                        at: *at,
                        entry: *entry,
                    })
                });
            // Newest by time: a change raised after a rejected one replaces it on the item.
            let change = changes
                .iter()
                .find(|(_, named, _, _)| named.as_deref().is_some_and(|named| same(named, &text)))
                .map(|(id, _, title, state)| json!({"id": id, "title": title, "state": state}));
            Item {
                n: index + 1,
                text,
                claim,
                change,
            }
        })
        .collect();
    Ok(Some(List { line, items }))
}

/// The item a claim or a raise names: number `n` of the thread's list. Refused, with what to
/// do, when the thread has no list or no such item. Nothing is recorded by this read.
pub async fn item(conn: &mut PgConnection, org: Uuid, thread: Uuid, n: i64) -> AppResult<Item> {
    let Some(list) = list(conn, org, thread).await? else {
        return Err(AppError::Invalid(
            "This thread has no list of remaining work, so there is no item to name. Nothing was recorded. Leave item out, or ask the thread's owner to list what is left: update threads/<threadId>/completion with one item per line, each starting with \"- \".".into(),
        ));
    };
    let count = list.items.len();
    usize::try_from(n)
        .ok()
        .and_then(|n| list.items.into_iter().find(|item| item.n == n))
        .ok_or_else(|| {
            AppError::Invalid(format!(
                "item={n} is not on this thread's list, which has {count} item{}. Nothing was recorded. Read the thread for its items and name one by its number.",
                if count == 1 { "" } else { "s" }
            ))
        })
}

/// Settles the claim `entry` just written on the item with the words `text`, when two members
/// claim one item at the same moment: both pass the read before the write, so both write.
/// Under one lock per thread, the first to settle keeps the claim, and the other's entry
/// becomes a plain comment. `true` when `entry` holds the item.
pub async fn settle(
    pool: &sqlx::PgPool,
    org: Uuid,
    thread: Uuid,
    entry: Uuid,
    text: &str,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("thread-claim:{thread}"))
        .execute(&mut *tx)
        .await?;
    let others: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT data->'item'->>'text' FROM thread_activity \
         WHERE org_id=$1 AND thread_id=$2 AND kind='comment' AND data->>'kind'='claim' AND id<>$3",
    )
    .bind(org)
    .bind(thread)
    .bind(entry)
    .fetch_all(&mut *tx)
    .await?;
    let lost = others
        .iter()
        .any(|other| other.as_deref().is_some_and(|other| same(other, text)));
    if lost {
        sqlx::query("UPDATE thread_activity SET data=data-'kind'-'item' WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(entry)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(!lost)
}

/// Names item `n` of `thread`'s list on the change `change` just raised there: its `raised`
/// entry carries the item, so the thread's line for the change and the item on the list both
/// show it. The raise stands whatever happens here: an item that is not on the list, or a
/// thread without a list, names nothing and says so.
pub async fn name(pool: &sqlx::PgPool, org: Uuid, thread: Uuid, change: &str, n: i64) -> Value {
    let named: AppResult<Option<Item>> = async {
        let mut conn = pool.acquire().await?;
        let found = list(&mut conn, org, thread).await?.and_then(|list| {
            list.items
                .into_iter()
                .find(|item| i64::try_from(item.n) == Ok(n))
        });
        if let Some(item) = &found {
            sqlx::query(
                "UPDATE thread_activity SET data=data||$4 WHERE id=(SELECT id FROM thread_activity \
                 WHERE org_id=$1 AND thread_id=$2 AND kind='change' AND subject_kind='change' AND subject_id=$3 \
                 AND data->>'state'='raised' ORDER BY created_at DESC,id DESC LIMIT 1)",
            )
            .bind(org)
            .bind(thread)
            .bind(change)
            .bind(self::named(item.n, &item.text))
            .execute(&mut *conn)
            .await?;
        }
        Ok(found)
    }
    .await;
    match named {
        Ok(Some(item)) => json!({
            "named": true,
            "item": item.n,
            "text": item.text,
            "claimedBy": item.claim.as_ref().map(|claim| json!({"memberId": claim.member, "name": claim.name})),
        }),
        Ok(None) => json!({
            "named": false,
            "guidance": format!("The change is raised, and it names no item: item={n} is not on this thread's list of remaining work. Read the thread for its items, then raise again with the same key and the item's number."),
        }),
        Err(_) => json!({
            "named": false,
            "guidance": "The change is raised, and the item could not be recorded on it this time. Raise again with the same key and item to name it.",
        }),
    }
}

/// What a claim comment's data carries beside its media: its kind and the item it names.
#[cfg(test)]
pub fn claim_data(n: usize, text: &str) -> Value {
    json!({"kind": KIND, "item": {"n": n, "text": text}})
}

/// What a change raised for an item carries in its `raised` entry, so the change names it.
pub fn named(n: usize, text: &str) -> Value {
    json!({"item": {"n": n, "text": text}})
}

/// The status detail of a thread whose "more coming" line is a list: its items on one line.
pub fn detail(line: &str) -> Option<String> {
    let items = items(line);
    (!items.is_empty()).then(|| items.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_a_list_when_its_lines_start_with_a_marker() {
        assert_eq!(
            items(
                "- Hosted tenants move to the new key type\n- Rotate the old keys\n- Remove the fallback"
            ),
            [
                "Hosted tenants move to the new key type",
                "Rotate the old keys",
                "Remove the fallback"
            ]
        );
        assert_eq!(
            items("1. First\n2) Second\n* Third"),
            ["First", "Second", "Third"]
        );
        // A heading before the list is not an item, and blank lines are skipped.
        assert_eq!(items("Left to do:\n\n- One\n\n- Two"), ["One", "Two"]);
    }

    #[test]
    fn a_plain_line_is_not_a_list() {
        assert!(items("The mobile check is left to the team.").is_empty());
        assert!(items("").is_empty());
        // A dash inside a sentence, a bare marker and a year are not items.
        assert!(items("Follow-up - the migration lands next").is_empty());
        assert!(items("- \n-").is_empty());
        assert!(items("2026. The year it ships").is_empty());
        assert_eq!(detail("The mobile check is left to the team."), None);
    }

    #[test]
    fn a_list_is_short() {
        let long: String = (1..=14).map(|n| format!("- item {n}\n")).collect();
        assert_eq!(items(&long).len(), ITEMS_MAX);
        assert_eq!(detail("- One\n- Two").as_deref(), Some("One; Two"));
    }

    #[test]
    fn an_item_is_the_same_whatever_its_case_and_spacing() {
        assert!(same("Rotate the  old keys", "rotate the old keys"));
        assert!(!same("Rotate the old keys", "Rotate the new keys"));
    }

    #[test]
    fn an_item_reads_with_its_claim_and_its_change() {
        let member = Uuid::new_v4();
        let entry = Uuid::new_v4();
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-07T09:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let item = Item {
            n: 2,
            text: "Rotate the old keys".into(),
            claim: Some(Claim {
                member,
                name: Some("Edwin Chow".into()),
                at,
                entry,
            }),
            change: Some(json!({"id": "submission:1", "title": "Rotate keys", "state": "pending"})),
        };
        let read = item.json();
        assert_eq!(read["item"], 2);
        assert_eq!(read["claimedBy"]["name"], "Edwin Chow");
        assert_eq!(read["claimEntryId"], json!(entry));
        assert_eq!(read["change"]["title"], "Rotate keys");
        let free = Item {
            n: 1,
            text: "Remove the fallback".into(),
            claim: None,
            change: None,
        }
        .json();
        assert!(free["claimedBy"].is_null());
        assert!(free["change"].is_null());
        assert_eq!(claim_data(2, "Rotate the old keys")["kind"], KIND);
        assert_eq!(named(2, "Rotate the old keys")["item"]["n"], 2);
    }
}
