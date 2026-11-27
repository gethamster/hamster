import { PillPicker } from './components/PillPicker';

export type NotificationProfile = 'all' | 'balanced' | 'none';
/** One level as the server defines it: the Settings API returns these, in the order Settings shows them. */
export type NotificationLevelInfo = { value: NotificationProfile; label: string; meaning: string };

/** What the chosen level sends, as the server words it. */
export const levelMeaning = (levels: NotificationLevelInfo[], value: NotificationProfile) =>
  levels.find(level => level.value === value)?.meaning ?? '';

/** All, Balanced, or None, each with what it sends. The same control on the Slack row and each agent connection. */
export function NotificationLevel({ id, levels, value, disabled, onChange }: {
  id: string;
  levels: NotificationLevelInfo[];
  value: NotificationProfile;
  disabled?: boolean;
  onChange: (profile: NotificationProfile) => void;
}) {
  return <PillPicker ariaLabel="Notifications" id={id} value={value} disabled={disabled}
    options={levels.map(level => ({ value: level.value, label: level.label, description: level.meaning }))}
    onChange={next => { const level = levels.find(item => item.value === next); if (level) onChange(level.value); }} />;
}
