import type { ReactNode } from 'react';
import { PillPicker, type PillPickerProps } from './PillPicker';
import { SettingsField } from './SettingsSection';

/** A labeled choice field shared by settings and standalone control surfaces. */
export function Choice({ label, items, empty, onValueChange, ...props }: Omit<PillPickerProps, 'ariaLabel' | 'options' | 'onChange' | 'variant'> & { label: string; items: { id: string; name: string; icon?: ReactNode }[]; empty?: string; onValueChange?: (value: string) => void }) {
  const placeholder = empty || `Choose ${label.toLowerCase()}`;
  return <SettingsField label={label}><PillPicker {...props} variant="field" ariaLabel={label}
    defaultValue={props.defaultValue ?? ''} required={props.required ?? !empty} onChange={onValueChange}
    options={[{ value: '', label: placeholder }, ...items.map(item => ({ value: item.id, label: item.name, icon: item.icon }))]} /></SettingsField>;
}
