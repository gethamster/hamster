//! The coding budget class: model calls of a delivery thread's built-in coding session.
//!
//! A reservation names it with `class: "coding"`. Its calls count in their own window per
//! thread conversation and in their own count of the instance's aggregate window, so the
//! coding session and the agent that supervises it never use up each other's calls.
//! Without `class`, a reservation is a conversation call, as before.
use super::denied;
use crate::error::AppResult;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// Which budget a model call charges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BudgetClass {
    /// The conversation's own calls: every call without `class`.
    Conversation,
    /// A delivery thread's built-in coding session.
    Coding,
}

impl BudgetClass {
    /// The request's `class`. Absent is a conversation call; `"coding"` is the only value.
    pub(crate) fn of(args: &Value) -> AppResult<Self> {
        match args.get("class") {
            None => Ok(Self::Conversation),
            Some(Value::String(class)) if class == "coding" => Ok(Self::Coding),
            Some(_) => Err(denied("reserve: unknown budget class")),
        }
    }

    /// The stored value (`model_interactive_budgets.class`, `model_call_permits.class`).
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Coding => "coding",
        }
    }
}

/// The coding class serves only a thread's delivery conversation: one with a `team_work`
/// row in the caller's organization.
pub(crate) async fn admit_delivery(
    conn: &mut PgConnection,
    organization: Uuid,
    conversation: Uuid,
) -> AppResult<()> {
    let delivery: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1 AND org_id=$2)",
    )
    .bind(conversation)
    .bind(organization)
    .fetch_one(&mut *conn)
    .await?;
    if delivery {
        Ok(())
    } else {
        Err(denied("reserve: coding class outside a delivery thread"))
    }
}

#[cfg(test)]
#[path = "coding_smoke.rs"]
mod smoke;

#[cfg(test)]
mod tests {
    use super::BudgetClass;
    use serde_json::json;

    #[test]
    fn class_is_absent_or_coding() {
        assert_eq!(
            BudgetClass::of(&json!({})).unwrap(),
            BudgetClass::Conversation
        );
        assert_eq!(
            BudgetClass::of(&json!({"class":"coding"})).unwrap(),
            BudgetClass::Coding
        );
        for other in [
            json!("conversation"),
            json!("Coding"),
            json!(""),
            json!(null),
            json!(1),
            json!(["coding"]),
        ] {
            assert!(
                BudgetClass::of(&json!({ "class": other })).is_err(),
                "{other}"
            );
        }
        assert_eq!(BudgetClass::Conversation.as_str(), "conversation");
        assert_eq!(BudgetClass::Coding.as_str(), "coding");
    }
}
