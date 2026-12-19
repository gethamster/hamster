export const MISSING_CHANNEL_LABEL = 'Saved channel the app is not in';
/** A saved channel whose name is unknown because Slack did not answer. */
export const SAVED_CHANNEL_LABEL = 'Saved channel';

/** Formats a Slack channel option label with a leading `#` unless it is the fallback missing label. */
export function formatChannelLabel(option) {
  const name = (option.name ?? '').trim();
  if (!name || name === MISSING_CHANNEL_LABEL || name === SAVED_CHANNEL_LABEL || name.startsWith('#')) return name;
  return `#${name}`;
}

/** Normalizes a project override against the active default channel so a choice matching the default stores as inherit. */
export function normalizeProjectDraft(draft, defaultChannel) {
  if (!draft || draft.mode === 'default') return { mode: 'default', channel: '' };
  if (draft.mode === 'off') return defaultChannel === '' ? { mode: 'default', channel: '' } : draft;
  if (draft.mode === 'channel' && draft.channel) {
    return draft.channel === defaultChannel ? { mode: 'default', channel: '' } : draft;
  }
  return { mode: 'default', channel: '' };
}

/** Encodes a project's effective choice as a deduplicated plain channel value (`'off'` or `'channel:<id>'`). */
export function encodeEffectiveProjectChoice(draft, defaultChannel) {
  const normalized = normalizeProjectDraft(draft, defaultChannel);
  if (normalized.mode === 'off') return 'off';
  if (normalized.mode === 'channel' && normalized.channel) return `channel:${normalized.channel}`;
  return defaultChannel ? `channel:${defaultChannel}` : 'off';
}

/** Decodes a plain channel `<select>` value back into an override (or inherit when it matches `defaultChannel`). */
export function decodeEffectiveProjectChoice(value, defaultChannel) {
  const defaultValue = defaultChannel ? `channel:${defaultChannel}` : 'off';
  if (value === defaultValue) return { mode: 'default', channel: '' };
  if (value === 'off') return { mode: 'off', channel: '' };
  if (value.startsWith('channel:')) return { mode: 'channel', channel: value.slice('channel:'.length) };
  return { mode: 'default', channel: '' };
}

/** Converts API `projectChannels` entries into a sparse map keyed by `projectId`. */
export function projectOverridesFromResponse(items) {
  const map = {};
  for (const item of items ?? []) {
    if (item.mode === 'off') map[item.projectId] = { mode: 'off', channel: '' };
    else if (item.mode === 'channel' && item.channel) map[item.projectId] = { mode: 'channel', channel: item.channel };
  }
  return map;
}

/** Builds the `projectChannels` PUT payload containing only explicit non-default overrides. */
export function buildChannelRoutingOverrides(projects, projectDrafts, defaultChannel) {
  return projects
    .map(project => {
      const draft = normalizeProjectDraft(projectDrafts[project.id], defaultChannel);
      return {
        projectId: project.id,
        mode: draft.mode,
        channel: draft.mode === 'channel' ? draft.channel : null,
      };
    })
    .filter(entry => entry.mode !== 'default');
}

/** Applies a single per-project `<select>` change to the sparse overrides map. */
export function applyProjectOverrideChange(currentDrafts, projectId, selectedValue, defaultChannel) {
  const nextDraft = decodeEffectiveProjectChoice(selectedValue, defaultChannel);
  const copy = { ...currentDrafts };
  if (nextDraft.mode === 'default') delete copy[projectId];
  else copy[projectId] = nextDraft;
  return copy;
}
