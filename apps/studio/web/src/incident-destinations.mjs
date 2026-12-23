/** An application is production when its environment, trimmed and lower-cased, is "production" or "prod". */
export function isProductionEnvironment(environment) {
  const value = String(environment ?? '').trim().toLowerCase();
  return value === 'production' || value === 'prod';
}

export const NOBODY_TOLD = 'Nobody is told. Incidents stay on the Signals page.';

export function nobodyIsTold(state) {
  return !state.notifyAdmins && !state.notifyAdders && !state.channel && !state.routes?.length;
}

/** Short summary for an application row, e.g. "admins and adder by DM, #ops". */
export function incidentAlertSummary(state) {
  if (!state) return '';
  if (!state.slackConnected) return 'nobody until Slack is connected';
  const people = [state.notifyAdmins && 'admins', state.notifyAdders && 'adder'].filter(Boolean).join(' and ');
  const routes = state.routes?.length ?? 0;
  const own = routes && (routes === 1 ? '1 service has its own' : `${routes} services have their own`);
  const parts = [people && `${people} by DM`, state.channel && `#${state.channel.name}`, own].filter(Boolean);
  return parts.length ? parts.join(', ') : 'nobody';
}

/** Who hears about one service's incidents instead, e.g. "jobs: Ana and Bo by DM, #ops". `channel` is the project's incident channel. */
export function routeSummary(route, channel) {
  const people = new Intl.ListFormat('en', { type: 'conjunction' }).format(route.people.map(person => person.name));
  const post = route.channel && (channel ? `#${channel.name}` : 'no channel chosen');
  return `${route.service}: ${[people && `${people} by DM`, post].filter(Boolean).join(', ')}`;
}
