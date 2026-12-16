use crate::AppState;
use crate::agent_access::{self, Grant};
use crate::auth::{self, CurrentUser};
use crate::error::{AppError, AppResult};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Personal,
    Instance,
    Organization,
    Project,
}

#[derive(Clone, Copy)]
pub enum Target {
    Personal,
    Instance,
    Organization(Uuid),
    Project(Uuid),
}

impl Target {
    pub fn scope(self) -> Scope {
        match self {
            Self::Personal => Scope::Personal,
            Self::Instance => Scope::Instance,
            Self::Organization(_) => Scope::Organization,
            Self::Project(_) => Scope::Project,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Authority<'a> {
    Browser(CurrentUser),
    Agent(&'a Grant),
}

#[derive(Clone, Copy)]
pub struct Caller<'a> {
    pub authority: Authority<'a>,
    pub target: Target,
}

impl Caller<'_> {
    pub fn is_browser(self) -> bool {
        matches!(self.authority, Authority::Browser(_))
    }

    pub fn actor(self) -> Uuid {
        match self.authority {
            Authority::Browser(user) => user.user_id,
            Authority::Agent(grant) => grant.actor_id,
        }
    }

    pub async fn recheck(self, state: &AppState) -> AppResult<()> {
        let grant = match self.authority {
            Authority::Agent(grant) => grant,
            Authority::Browser(user) => return recheck_browser(state, user).await,
        };
        let live = match self.target {
            Target::Project(project) => {
                agent_access::active_grant(state, grant.id, project).await?
            }
            _ => agent_access::home_grant(state, grant.id).await?,
        };
        if live.actor_id != grant.actor_id
            || live.org_id != grant.org_id
            || matches!(self.target, Target::Organization(org) if org != live.org_id)
        {
            return Err(AppError::Forbidden);
        }
        Ok(())
    }
}

async fn recheck_browser(state: &AppState, user: CurrentUser) -> AppResult<()> {
    if auth::session_active(state, user.session_id, user.user_id).await? {
        return Ok(());
    }
    Err(AppError::Unauthorized)
}

type Operation<'a, T> = Pin<Box<dyn Future<Output = AppResult<T>> + Send + 'a>>;

#[derive(Clone, Copy)]
pub enum Visibility {
    Hidden,
    NameAndReason(&'static str),
}

pub struct Definition {
    pub key: &'static str,
    pub scope: Scope,
    pub page: &'static str,
    pub label: &'static str,
    pub search_words: &'static [&'static str],
    pub kind: ValueKind,
    pub visibility: Visibility,
    pub resolve: for<'a> fn(&'a AppState, Caller<'a>) -> Operation<'a, Resolution>,
    pub change:
        Option<for<'a> fn(&'a AppState, Caller<'a>, InputValue, InputValue) -> Operation<'a, ()>>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ValueKind {
    Text {
        #[serde(skip_serializing_if = "Option::is_none")]
        max_chars: Option<usize>,
    },
    Choice {
        options: &'static [&'static str],
    },
    Boolean,
    Secret,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(untagged)]
pub enum InputValue {
    Text(String),
    Boolean(bool),
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum SafeValue {
    Absent,
    Text(String),
    Boolean(bool),
    SecretPresence { present: bool },
}

pub enum Resolution {
    Refused,
    Readable {
        value: SafeValue,
    },
    Changeable {
        value: SafeValue,
    },
    NeedsPerson {
        value: SafeValue,
        reason: &'static str,
        url: String,
    },
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Availability {
    NameOnly {
        reason: &'static str,
    },
    Readable {
        value: SafeValue,
    },
    Changeable {
        value: SafeValue,
    },
    NeedsPerson {
        value: SafeValue,
        reason: &'static str,
        url: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub key: &'static str,
    pub scope: Scope,
    pub label: &'static str,
    pub valid_values: ValueKind,
    #[serde(flatten)]
    pub availability: Availability,
}

impl Definition {
    pub async fn entry(&self, state: &AppState, caller: Caller<'_>) -> AppResult<Option<Entry>> {
        if self.scope != caller.target.scope() {
            return Ok(None);
        }
        let availability = match (self.resolve)(state, caller).await? {
            Resolution::Refused => match self.visibility {
                Visibility::Hidden => return Ok(None),
                Visibility::NameAndReason(reason) => Availability::NameOnly { reason },
            },
            Resolution::Changeable { value } if self.change.is_none() => {
                Availability::Readable { value }
            }
            Resolution::Readable { value } => Availability::Readable { value },
            Resolution::Changeable { value } => Availability::Changeable { value },
            Resolution::NeedsPerson { value, reason, url } => {
                Availability::NeedsPerson { value, reason, url }
            }
        };
        let value = match &availability {
            Availability::Readable { value }
            | Availability::Changeable { value }
            | Availability::NeedsPerson { value, .. } => Some(value),
            _ => None,
        };
        if matches!(self.kind, ValueKind::Secret)
            && value.is_some_and(|value| !matches!(value, SafeValue::SecretPresence { .. }))
        {
            return Err(AppError::Internal(anyhow::anyhow!(
                "Secret setting returned something other than presence"
            )));
        }
        Ok(Some(Entry {
            key: self.key,
            scope: self.scope,
            label: self.label,
            valid_values: self.kind,
            availability,
        }))
    }
}
