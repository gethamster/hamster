// Notice copy for Studio Web Inference -> Models when connected providers cannot serve models directly.

const listFormat = new Intl.ListFormat('en', { type: 'conjunction' });

/**
 * The Personal tab also offers instance providers; the Instance tab offers only instance providers.
 * @param {'personal' | 'instance'} tab
 * @param {'personal' | 'instance' | string} itemScope
 */
export function visibleInScope(tab, itemScope) {
  return tab === 'personal'
    ? itemScope === 'personal' || itemScope === 'instance'
    : itemScope === 'instance';
}

/**
 * @param {{ state: string; selected: boolean; usable?: boolean }} connection
 */
function isUsableApiKeyConnection(connection) {
  return connection.state === 'active' && connection.selected && connection.usable !== false;
}

/**
 * True when an organization/instance default model is active: either the installation
 * supplies a default model, or an instance model default points to a usable instance connection.
 * @param {{
 *   installationDefault: { provider: string; modelId: string; source: 'installation' } | null;
 *   connections: Array<{ id: string; scope: string; state: string; selected: boolean; usable?: boolean }>;
 *   defaults: Array<{ scope: string; role: string; connectionId: string; modelId: string }>;
 * }} settings
 */
export function hasActiveOrgDefault(settings) {
  if (settings.installationDefault) return true;
  const usableInstanceIds = new Set(
    settings.connections
      .filter(item => item.scope === 'instance' && isUsableApiKeyConnection(item))
      .map(item => item.id),
  );
  return settings.defaults.some(
    item => item.scope === 'instance' && item.role !== 'decisions' && usableInstanceIds.has(item.connectionId),
  );
}

/**
 * Builds the status banner for Inference -> Models when connected providers cannot
 * appear in the model pickers. Returns null when no banner should be shown.
 *
 * @param {{
 *   installationDefault: { provider: string; modelId: string; source: 'installation' } | null;
 *   connections: Array<{ id: string; scope: string; state: string; selected: boolean; usable?: boolean }>;
 *   defaults: Array<{ scope: string; role: string; connectionId: string; modelId: string }>;
 *   unusable: Array<{ name: string; scope: string; category: string }>;
 * }} settings
 * @param {'personal' | 'instance'} tab
 * @param {string} openProvidersLabel
 * @returns {{ label: string; description: string; actionLabel: string } | null}
 */
export function modelProviderNotice(settings, tab, openProvidersLabel) {
  const shown = settings.unusable.filter(item => visibleInScope(tab, item.scope));
  if (!shown.length) return null;

  const subscriptions = [...new Set(shown.filter(item => item.category === 'Subscription').map(item => item.name))];
  const others = [...new Set(shown.filter(item => item.category !== 'Subscription').map(item => item.name))];

  if (subscriptions.length > 0 && others.length === 0) {
    const hasOwnApiKeyProvider = settings.connections.some(
      item => item.scope === tab && isUsableApiKeyConnection(item),
    );
    if (hasOwnApiKeyProvider) return null;

    const names = listFormat.format(subscriptions);
    const plural = subscriptions.length > 1;
    if (hasActiveOrgDefault(settings)) {
      const firstSentence = plural
        ? `Your ${names} subscriptions run as coding tools in threads.`
        : `Your ${names} subscription runs as a coding tool in threads.`;
      return {
        label: 'Using organization default models',
        description: `${firstSentence} Add an API key in Connections to choose your own models here.`,
        actionLabel: 'Add API key',
      };
    }

    const firstSentence = plural
      ? `${names} subscriptions run only as coding tools in threads.`
      : `Your ${names} subscription runs only as a coding tool in threads.`;
    return {
      label: 'No API-key providers connected',
      description: `${firstSentence} Add an API key in Connections to choose models here.`,
      actionLabel: 'Add API key',
    };
  }

  const description = [
    subscriptions.length ? `${listFormat.format(subscriptions)} ${subscriptions.length > 1 ? 'run' : 'runs'} only as a coding tool in threads.` : '',
    others.length ? `${listFormat.format(others)} can’t serve models here yet.` : '',
    'Connect an API key provider to choose models here.',
  ].filter(Boolean).join(' ');

  return {
    label: 'Model providers unavailable',
    description,
    actionLabel: openProvidersLabel,
  };
}
