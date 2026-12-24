//! The bound minion's health route (`crate::minion::HEALTH_PATH`): the binding this
//! agent loaded.
use adam::channel::{
    compiled_channel::Channel,
    define_channel::{ChannelDefinition, define_channel},
    http::ChannelResponse,
    routes::get,
};
use http::StatusCode;

pub fn channel() -> Channel {
    define_channel(ChannelDefinition::<()>::new(vec![get(
        crate::minion::HEALTH_PATH,
        |_, _| async { Ok(health(crate::minion::binding())) },
    )]))
}

/// The loaded binding's health; an agent without a binding is no minion.
fn health(binding: anyhow::Result<Option<&crate::minion::Binding>>) -> ChannelResponse {
    match binding {
        Ok(Some(binding)) => ChannelResponse::ok_json(&crate::minion::Health::from(binding)),
        Ok(None) => ChannelResponse::new(StatusCode::NOT_FOUND),
        Err(error) => {
            tracing::error!(failure = %error, "Minion binding unreadable");
            ChannelResponse::new(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minion::{Binding, Health};

    fn body(response: &ChannelResponse) -> serde_json::Value {
        match &response.body {
            adam::channel::http::ResponseBody::Bytes(bytes) => {
                serde_json::from_slice(bytes).unwrap()
            }
            adam::channel::http::ResponseBody::Stream(_) => panic!("health is not streamed"),
        }
    }

    #[test]
    fn health_reports_the_loaded_binding() {
        let binding = Binding {
            binding_id: uuid::Uuid::from_u128(4),
            kind: "thread".into(),
            thread_id: Some(uuid::Uuid::from_u128(1)),
            workspace_id: uuid::Uuid::from_u128(2),
            provider: "openshell".into(),
            sandbox_id: "sandbox-1".into(),
            sandbox_name: "tm-1".into(),
            generation: 4,
        };
        let response = health(Ok(Some(&binding)));
        assert_eq!(response.status, StatusCode::OK);
        let reported = body(&response);
        assert_eq!(
            reported,
            serde_json::json!({"bindingId": binding.binding_id, "generation": 4, "runningCommands": 0})
        );
        assert_eq!(
            serde_json::from_value::<Health>(reported).unwrap(),
            Health::from(&binding)
        );
        // An agent from before 24 December 2026 does not count its commands.
        let earlier = serde_json::json!({"bindingId": binding.binding_id, "generation": 4});
        let earlier: Health = serde_json::from_value(earlier).unwrap();
        assert_eq!(earlier.running_commands, None);
    }

    #[test]
    fn an_agent_without_a_binding_reports_none() {
        assert_eq!(health(Ok(None)).status, StatusCode::NOT_FOUND);
        assert_eq!(
            health(Err(anyhow::anyhow!("unreadable"))).status,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
