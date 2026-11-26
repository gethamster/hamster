// What a member sees about their own Slack direct-message switch (Settings > Agents).

/** The row's one line of help: Slack not linked, the admin's setting off, or what the switch does. */
export function directMessagesHelp(state) {
  if (!state?.linked) return "Slack isn't linked. In Slack, send /hamster updates to the Supabuild app and open the link it sends.";
  if (!state.adminEnabled) return 'An admin turned off direct messages for this Slack app, so none are sent to anyone. Your choice here is saved for when they turn it on.';
  return state.enabled ? 'The Supabuild app sends you questions and teammates’ messages in Slack.' : 'The Supabuild app does not send you questions in Slack. Find them here.';
}
