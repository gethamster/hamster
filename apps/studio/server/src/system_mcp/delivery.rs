//! `delivery`: what Settings > Delivery shows and changes (`crate::delivery_settings`), for an
//! agent of an admin of this instance, in the grant's project: the Docker mode, the size a new
//! delivery sandbox starts at and the largest size it may step up to.
use crate::{agent_access::Grant, delivery_settings, error::AppResult};
use serde_json::Value;

pub const GET: &str = "delivery.get";
pub const SAVE: &str = "delivery.save";
pub const OPERATIONS: [&str; 2] = [GET, SAVE];

pub(super) async fn execute(
    state: &crate::AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    if operation == SAVE {
        let text = |name: &str| args[name].as_str().map(str::to_owned);
        let preview_links = match text("previewLinks").as_deref() {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(_) => {
                return Err(crate::error::AppError::Invalid(
                    "previewLinks is on or off. Choose one of them.".into(),
                ));
            }
        };
        let change = delivery_settings::Change {
            docker: text("docker"),
            size: text("size"),
            largest_size: text("largestSize"),
            preview_links,
        };
        return delivery_settings::save_in(state, actor, org, project, &change).await;
    }
    delivery_settings::read_in(state, actor, org, project).await
}
