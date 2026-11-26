import { Choice } from './admin/AdminControls';

export const NOTIFICATION_PROFILES = [
  { value: 'all', label: 'All' },
  { value: 'balanced', label: 'Balanced' },
  { value: 'none', label: 'None' },
] as const;

export type NotificationProfile = (typeof NOTIFICATION_PROFILES)[number]['value'];

export const NOTIFICATION_COPY: Record<NotificationProfile, string> = {
  all: 'Every update, including progress and results.',
  balanced: 'Questions, direct messages, decisions, proposals, and reviews.',
  none: 'No updates.',
};

/** All, Balanced, or None. The same control on the Slack row and each agent connection. */
export function NotificationLevel({ id, value, disabled, onChange }: {
  id: string;
  value: NotificationProfile;
  disabled?: boolean;
  onChange: (profile: NotificationProfile) => void;
}) {
  return <Choice label="Notifications" id={id} value={value} disabled={disabled}
    items={NOTIFICATION_PROFILES.map(item => ({ id: item.value, name: item.label }))}
    onValueChange={next => { if (next === 'all' || next === 'balanced' || next === 'none') onChange(next); }} />;
}
