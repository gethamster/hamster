/** An application is production when its environment, trimmed and lower-cased, is "production" or "prod". */
export function isProductionEnvironment(environment) {
  const value = String(environment ?? '').trim().toLowerCase();
  return value === 'production' || value === 'prod';
}

export const NOBODY_TOLD = 'Nobody is told. Incidents stay on the Signals page.';

export function nobodyIsTold(state) {
  return !state.notifyAdmins && !state.notifyAdders && !state.channel;
}

/** Short summary for an application row, e.g. "admins and adder by DM, #ops". */
export function incidentAlertSummary(state) {
  if (!state) return '';
  if (!state.slackConnected) return 'nobody until Slack is connected';
  const people = [state.notifyAdmins && 'admins', state.notifyAdders && 'adder'].filter(Boolean).join(' and ');
  const parts = [people && `${people} by DM`, state.channel && `#${state.channel.name}`].filter(Boolean);
  return parts.length ? parts.join(', ') : 'nobody';
}
