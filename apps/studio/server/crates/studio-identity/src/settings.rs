use crate::AppState;
use crate::agent_access::{self, Grant};
use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use serde::Serialize;
use std::pin::Pin;
use std::{borrow::Cow, collections::BTreeMap, future::Future};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Personal,
    Instance,
    Organization,
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Instance => "instance",
            Self::Organization => "organization",
            Self::Project => "project",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Target {
    Personal,
    Instance,
    /// An agent caller always targets its own grant's organization. A browser caller names any
    /// organization in the URL, so each organization page checks the caller's authority there.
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
            Authority::Browser(_) => return Ok(()),
        };
        let live = agent_access::active_grant(state, grant.id, grant.project_id).await?;
        if live.actor_id != grant.actor_id || live.org_id != grant.org_id {
            return Err(AppError::Forbidden);
        }
        Ok(())
    }

    /// The agent's person, for a call to a Settings page's own route, once the connection
    /// is re-read. A browser caller has no agent person.
    pub async fn person(self, state: &AppState) -> AppResult<crate::auth::AgentPerson> {
        let Authority::Agent(grant) = self.authority else {
            return Err(AppError::Forbidden);
        };
        self.recheck(state).await?;
        Ok(crate::auth::AgentPerson::of(grant.actor_id))
    }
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
    pub entries: Entries,
}

pub enum Entries {
    One {
        kind: ValueKind,
        visibility: Visibility,
        resolve: for<'a> fn(&'a AppState, Caller<'a>) -> Operation<'a, Resolution>,
        change: Option<
            for<'a> fn(
                &'a AppState,
                Caller<'a>,
                InputValue,
                InputValue,
            ) -> Operation<'a, SafeValue>,
        >,
    },
    Rows(Rows),
}

pub struct Row {
    pub id: String,
    pub label: String,
    pub kind: ValueKind,
    pub revision: i64,
    pub can_remove: bool,
    pub availability: Availability,
}

pub type Form = BTreeMap<&'static str, InputValue>;

pub struct Rows {
    pub read: for<'a> fn(&'a AppState, Caller<'a>, &'a str) -> Operation<'a, Option<Row>>,
    pub list: for<'a> fn(&'a AppState, Caller<'a>) -> Operation<'a, Vec<Row>>,
    pub change: for<'a> fn(&'a AppState, Caller<'a>, &'a str, i64, Form) -> Operation<'a, Row>,
    pub end: Option<for<'a> fn(&'a AppState, Caller<'a>, &'a str, i64) -> Operation<'a, ()>>,
    /// Whether the caller can open the page, so search finds it while it has no rows yet.
    pub opens: for<'a> fn(&'a AppState, Caller<'a>) -> Operation<'a, bool>,
    /// What the page's entry says while it has no rows: how the first one is added.
    pub empty: &'static str,
}

#[derive(Clone, Copy, Serialize)]
pub struct Field {
    pub name: &'static str,
    pub kind: ValueKind,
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
    Choices {
        options: &'static [&'static str],
        min: usize,
        max: usize,
    },
    Boolean,
    Texts,
    Secret,
    Address {
        max_bytes: usize,
    },
    TextBytes {
        max_bytes: usize,
    },
    Records {
        fields: &'static [Field],
    },
    Fields {
        fields: &'static [Field],
    },
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(untagged)]
pub enum InputValue {
    Text(String),
    Boolean(bool),
    Many(Vec<String>),
    Fields(BTreeMap<String, InputValue>),
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum SafeValue {
    Absent,
    Text(String),
    Boolean(bool),
    Many(Vec<String>),
    SecretPresence { present: bool },
    Fields(BTreeMap<&'static str, SafeValue>),
    Records(Vec<BTreeMap<&'static str, SafeValue>>),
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
    pub key: Cow<'static, str>,
    pub scope: Scope,
    pub label: Cow<'static, str>,
    pub valid_values: ValueKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_remove: Option<bool>,
    #[serde(flatten)]
    pub availability: Availability,
}

impl Definition {
    pub async fn entry(&self, state: &AppState, caller: Caller<'_>) -> AppResult<Option<Entry>> {
        if self.scope != caller.target.scope() {
            return Ok(None);
        }
        let Entries::One { resolve, .. } = self.entries else {
            return Ok(None);
        };
        self.entry_for(resolve(state, caller).await?)
    }

    pub fn entry_for(&self, resolution: Resolution) -> AppResult<Option<Entry>> {
        let Entries::One {
            kind,
            visibility,
            change,
            ..
        } = self.entries
        else {
            return Ok(None);
        };
        let availability = match resolution {
            Resolution::Refused => match visibility {
                Visibility::Hidden => return Ok(None),
                Visibility::NameAndReason(reason) => Availability::NameOnly { reason },
            },
            Resolution::Changeable { value } if change.is_none() => {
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
        if matches!(kind, ValueKind::Secret)
            && value.is_some_and(|value| !matches!(value, SafeValue::SecretPresence { .. }))
        {
            return Err(AppError::Internal(anyhow::anyhow!(
                "Secret setting returned something other than presence"
            )));
        }
        Ok(Some(Entry {
            key: self.key.into(),
            scope: self.scope,
            label: self.label.into(),
            valid_values: kind,
            revision: None,
            can_remove: None,
            availability,
        }))
    }
}
