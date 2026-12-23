//! Who hears about an incident of the application just added: one line in the reply after Set it
//! up, from the list the alerts use (`incident_notice`). Outside a direct message it names no
//! person and no private channel.
use super::*;
use crate::chat::incident_notice;
use crate::chat::media::escape;

pub(super) struct Told {
    pub names: Vec<String>,
    /// The incident channel that gets posts now.
    pub channel: Option<String>,
    /// Some service has its own alerts. Which one the application reports as is not known yet.
    pub routed: bool,
}

/// The line for this setup. A failed read is logged and gives no line: the reply matters more.
pub(super) async fn read_line(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    setup: &Setup,
    direct: bool,
) -> Option<String> {
    let read = async {
        let names = incident_notice::recipient_names(&state.pool, org, project).await?;
        let channel = incident_notice::channel(&state.pool, project).await?.live();
        let channel = channel.map(|(_, c)| c.name.unwrap_or(c.id));
        let routed = !incident_notice::routes::load(&state.pool, project)
            .await?
            .is_empty();
        Ok::<_, AppError>(Told {
            names,
            channel,
            routed,
        })
    };
    let told = read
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
    let names: Vec<String> = told.names.iter().map(|name| escape(name)).collect();
    let people = match (names.as_slice(), direct) {
        ([], _) => None,
        ([one], true) => Some(format!("DM {one}")),
        ([rest @ .., last], true) => Some(format!("DM {} and {last}", rest.join(", "))),
        ([_], false) => Some("send a direct message to 1 person".into()),
        (all, false) => Some(format!("send a direct message to {} people", all.len())),
    };
    let post = told.channel.as_ref().map(|channel| match direct {
        true => format!("post in #{}", escape(channel)),
        false => "post in the project's incident channel".into(),
    });
    let does: Vec<String> = people.into_iter().chain(post).collect();
    let opens = format!("When errors repeat in *{name}*, I open an incident");
    let settings = format!("[Settings → Telemetry]({settings})");
    let own = match told.routed {
        true => " A service with its own alerts tells the people chosen for it instead.",
        false => "",
    };
    Some(if does.is_empty() {
        format!(
            "{opens}, but nobody gets a message about it now. Choose who is told in {settings}.{own}"
        )
    } else {
        format!(
            "{opens} and {}. Change this in {settings}.{own}",
            does.join(" and ")
        )
    })
}
