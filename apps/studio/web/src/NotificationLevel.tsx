import { PillPicker } from './components/PillPicker';

/** The three levels and their names. Fixed here so the picker always works; what each sends comes from the server. */
export const NOTIFICATION_LEVELS = [
  { value: 'all', label: 'All' },
  { value: 'balanced', label: 'Balanced' },
  { value: 'none', label: 'None' },
] as const;

export type NotificationProfile = (typeof NOTIFICATION_LEVELS)[number]['value'];
/** One level as the server defines it: the Settings API returns these, in the order Settings shows them. */
export type NotificationLevelInfo = { value: NotificationProfile; label: string; meaning: string };

/** What the chosen level sends, as the server words it; empty when the server sent no levels. */
export const levelMeaning = (levels: NotificationLevelInfo[] | undefined, value: NotificationProfile) =>
  levels?.find(level => level.value === value)?.meaning ?? '';

/** All, Balanced, or None, each with what it sends when the server says. The same control on the Slack row and each agent connection; `noneLabel` is the Slack row's own name for None. */
export function NotificationLevel({ id, levels, value, disabled, noneLabel = 'None', onChange }: {
  id: string;
  noneLabel?: string;
  levels?: NotificationLevelInfo[];
  value: NotificationProfile;
  disabled?: boolean;
  onChange: (profile: NotificationProfile) => void;
}) {
  return <PillPicker ariaLabel="Notifications" id={id} value={value} disabled={disabled}
    options={NOTIFICATION_LEVELS.map(level => ({ ...level, label: level.value === 'none' ? noneLabel : level.label, description: levelMeaning(levels, level.value) || undefined }))}
    onChange={next => { const level = NOTIFICATION_LEVELS.find(item => item.value === next); if (level) onChange(level.value); }} />;
}
