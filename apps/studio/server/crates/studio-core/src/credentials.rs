//! Backend credentials configured per organization (`STUDIO_BACKEND_CREDENTIALS_JSON`).

use serde::Deserialize;
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    pub organization_id: Uuid,
    pub tenant_id: String,
    pub horde_token: Option<String>,
    pub releases_token: Option<String>,
    pub releases_scope: Option<ReleaseScope>,
    pub signals_token: Option<String>,
    pub signals_diagnosis_token: Option<String>,
    pub signals_connection: Option<SignalsConnection>,
    pub repo: Option<String>,
}

/// An existing release project connected independently of the delivery runtime.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseScope {
    pub tenant_id: String,
    pub project_id: String,
}

/// A private Signals backend for one Studio project within a repository binding.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignalsConnection {
    pub studio_project_id: Uuid,
    pub url: String,
    pub token: String,
    pub diagnosis_token: Option<String>,
}
