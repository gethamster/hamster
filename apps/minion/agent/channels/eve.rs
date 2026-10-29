use adam::channels::auth::AuthFn;
use adam::channels::eve::{channel::eve_channel, types::EveChannelInput};

pub fn __adam_default() -> adam::Export {
    let auth = AuthFn::new(|request| async move {
        system_agent::conversation_auth::authenticate_live(&request)
            .await
            .map(Some)
    });
    eve_channel(EveChannelInput::new(vec![auth]).enforce_session_ownership(true)).into_export()
}
