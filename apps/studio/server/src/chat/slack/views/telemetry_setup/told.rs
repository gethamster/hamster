//! Who hears about an incident of the application just added: one line in the reply after Set it
//! up, from the list the alerts use (`incident_notice`). Outside a direct message it names no
//! person and no private channel.
use super::*;
use crate::chat::incident_notice::{self, Told};

/// The line for this setup. A failed read is logged and gives no line: the reply matters more.
pub(super) async fn read_line(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    setup: &Setup,
    direct: bool,
) -> Option<String> {
    let told = incident_notice::told(&state.pool, org, project)
        .await
        .inspect_err(|error| tracing::warn!(%project, %error, "who hears about incidents not read"))
        .ok();
    line(
        &setup.name,
        &setup.environment,
        direct,
        told.as_ref(),
        &telemetry::telemetry_link(state, project),
        &links::signals_incidents(state.config.origin(), project),
    )
}

pub(super) fn line(
    name: &str,
    environment: &str,
    direct: bool,
    told: Option<&Told>,
    settings: &str,
    signals: &str,
) -> Option<String> {
    if !incident_notice::production_environment(environment) {
        return Some(format!(
            "I send messages only about production incidents. Incidents in {environment} show on [Signals]({signals})."
        ));
    }
    let told = told?;
    let does = told.phrase(direct);
    let opens = format!("When errors repeat in *{name}*, I open an incident");
    let settings = format!("[Settings → Telemetry]({settings})");
    // Which service the application reports as is not known yet.
    let own = match told.routes.is_empty() {
        true => "",
        false => " A service with its own alerts tells the people chosen for it instead.",
    };
    Some(match does {
        Some(does) => format!("{opens} and {does}. Change this in {settings}.{own}"),
        None => format!(
            "{opens}, but nobody gets a message about it now. Choose who is told in {settings}.{own}"
        ),
    })
}
