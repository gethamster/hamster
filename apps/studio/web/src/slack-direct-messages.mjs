// What a member sees about their own Slack direct-message switch (Settings > Agents).
import { PRODUCT_NAME } from './product-name.mjs';

/** Where Slack asks run, and the page that changes that project. Empty when the app has no project. */
export function askProjectText(projectName) {
  if (!projectName) return '';
  return `Asks run in ${projectName}. An admin changes that project in Organization → Agents.`;
}

/** What Slack calls the level that sends no direct messages: the work still shows on the app's Home. */
export const HOME_ONLY = 'Home only';

/** The server's levels as the Slack row words them. An agent connection keeps None, "No updates." */
export function slackNotificationLevels(levels) {
  return levels?.map(level => level.value === 'none'
    ? { ...level, label: HOME_ONLY, meaning: `No direct messages. What needs you shows on the ${PRODUCT_NAME} app's Home in Slack.` }
    : level);
}

/** The row's one line of help: Slack not linked, or what the switch does. */
export function directMessagesHelp(state) {
  if (!state?.linked) return `Slack isn't linked. In Slack, send /hamster updates to the ${PRODUCT_NAME} app and open the link it sends.`;
  return state.enabled ? `The ${PRODUCT_NAME} app sends you questions and teammates’ messages in Slack.` : `The ${PRODUCT_NAME} app does not send you questions in Slack. Find them here.`;
}
