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
    pub signals_token: Option<String>,
    pub signals_diagnosis_token: Option<String>,
    pub repo: Option<String>,
}
