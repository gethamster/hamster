export const MISSING_CHANNEL_LABEL = 'Saved channel the app is not in';
/** A saved channel whose name is unknown because Slack did not answer. */
export const SAVED_CHANNEL_LABEL = 'Saved channel';
/** Project select value when the project follows the Default row. */
export const DEFAULT_PROJECT_CHOICE = 'default';
/** Hover and focus text for a restricted project's lock in the Work in Slack table. */
export const PRIVATE_PROJECT_HINT = 'Private project, so its decisions skip the Default channel and stay off until you pick a private channel.';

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

/** Encodes a project's select value: `default` when it follows the Default row, otherwise Off or a channel. */
export function encodeProjectSelectValue(draft, defaultChannel) {
  const normalized = normalizeProjectDraft(draft, defaultChannel);
  if (normalized.mode === 'off') return 'off';
  if (normalized.mode === 'channel' && normalized.channel) return `channel:${normalized.channel}`;
  return DEFAULT_PROJECT_CHOICE;
}

/** Restricted projects never inherit Default for Decisions: no override shows Off, matching the server. */
export function encodeRestrictedDecisionsSelectValue(draft) {
  if (draft?.mode === 'channel' && draft.channel) return `channel:${draft.channel}`;
  return 'off';
}

/** Decodes a project `<select>` value back into an override, or inherit when Default is chosen. */
export function decodeProjectSelectValue(value) {
  if (value === DEFAULT_PROJECT_CHOICE) return { mode: 'default', channel: '' };
  if (value === 'off') return { mode: 'off', channel: '' };
  if (typeof value === 'string' && value.startsWith('channel:')) return { mode: 'channel', channel: value.slice('channel:'.length) };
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

/** Builds the `projectChannels` PUT payload containing only explicit non-default overrides.
 * Restricted projects keep a channel even when it matches Default, because they never inherit Default. */
export function buildChannelRoutingOverrides(projects, projectDrafts, defaultChannel, restrictedIds) {
  const restricted = restrictedIds instanceof Set ? restrictedIds : new Set(restrictedIds ?? []);
  return projects
    .map(project => {
      if (restricted.has(project.id)) {
        const draft = projectDrafts[project.id];
        if (draft?.mode === 'channel' && draft.channel) {
          return { projectId: project.id, mode: 'channel', channel: draft.channel };
        }
        if (draft?.mode === 'off') return { projectId: project.id, mode: 'off', channel: null };
        return { projectId: project.id, mode: 'default', channel: null };
      }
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
  const nextDraft = selectedValue === DEFAULT_PROJECT_CHOICE || selectedValue === 'off' || (typeof selectedValue === 'string' && selectedValue.startsWith('channel:'))
    ? decodeProjectSelectValue(selectedValue)
    : decodeEffectiveProjectChoice(selectedValue, defaultChannel);
  const copy = { ...currentDrafts };
  const normalized = normalizeProjectDraft(nextDraft, defaultChannel);
  if (normalized.mode === 'default') delete copy[projectId];
  else copy[projectId] = normalized.mode === 'off' ? { mode: 'off', channel: '' } : normalized;
  return copy;
}

/** Restricted Decisions Off clears the override: inherit already means Off for that project.
 * A chosen channel stays even when it matches Default, because restricted projects never inherit Default. */
export function applyRestrictedDecisionsOverrideChange(currentDrafts, projectId, selectedValue) {
  const copy = { ...currentDrafts };
  if (selectedValue === 'off' || selectedValue === DEFAULT_PROJECT_CHOICE) {
    delete copy[projectId];
    return copy;
  }
  if (typeof selectedValue === 'string' && selectedValue.startsWith('channel:')) {
    copy[projectId] = { mode: 'channel', channel: selectedValue.slice('channel:'.length) };
    return copy;
  }
  return copy;
}

/** Invite command shown in the Work in Slack footer. */
export function inviteCommand(appName) {
  return appName && appName !== 'the app' ? `/invite @${appName}` : '/invite';
}

/** How long the invite chip shows a check after a successful copy. */
export const COPY_COMMAND_FEEDBACK_MS = 1500;
