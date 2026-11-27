// What a member sees about their own Slack direct-message switch (Settings > Agents).
import { PRODUCT_NAME } from './product-name.mjs';

/** Where Slack asks run, and the page that changes that project. Empty when the app has no project. */
export function askProjectText(projectName) {
  if (!projectName) return '';
  return `Asks run in ${projectName}. An admin changes that project in Organization → Agents.`;
}

/** The row's one line of help: Slack not linked, the admin's setting off, or what the switch does. */
export function directMessagesHelp(state) {
  if (!state?.linked) return `Slack isn't linked. In Slack, send /hamster updates to the ${PRODUCT_NAME} app and open the link it sends.`;
  if (!state.adminEnabled) return 'An admin turned off direct messages for this Slack app, so none are sent to anyone. Your choice here is saved for when they turn it on.';
  return state.enabled ? `The ${PRODUCT_NAME} app sends you questions and teammates’ messages in Slack.` : `The ${PRODUCT_NAME} app does not send you questions in Slack. Find them here.`;
}
