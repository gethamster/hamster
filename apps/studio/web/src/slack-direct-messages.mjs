// What a member sees about their own Slack direct-message switch (Settings > Agents).
import { PRODUCT_NAME } from './product-name.mjs';

/** What Slack calls the level that sends no direct messages: the work still shows on the app's Home. */
export const HOME_ONLY = 'Home only';

/** The server's levels as the Slack row words them. An agent connection keeps None, "No updates." */
export function slackNotificationLevels(levels) {
  return levels?.map(level => level.value === 'none'
    ? { ...level, label: HOME_ONLY, meaning: `No direct messages. What needs you shows on the ${PRODUCT_NAME} app's Home in Slack.` }
    : level);
}

/** The row's help until Slack is linked. A linked member reads their level's own meaning. */
export const SLACK_NOT_LINKED = `Slack isn't linked. In Slack, send /hamster updates to the ${PRODUCT_NAME} app and open the link it sends.`;
