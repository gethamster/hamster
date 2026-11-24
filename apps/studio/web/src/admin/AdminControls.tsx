import { isValidElement, type ComponentPropsWithoutRef, type ReactNode } from 'react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PillPicker, type PillPickerProps } from '@/components/PillPicker';
import type { Named } from './admin-types';
import { SettingsSection } from '@/components/SettingsSection';
import { toast } from '@/components/ui/sonner';
import { userMessage } from '../api-errors.mjs';

export function Field({ label, children }: { label: string; children: ReactNode }) {
  // A <label> forwards every click on the row to its button, so a picker in a label row reopens on any click
  // beside it. Picker rows are a <div>; the picker names itself with aria-label.
  const Row = isValidElement(children) && children.type === PillPicker ? 'div' : 'label';
  return <Row className="settings-field">
    <span className="settings-field-label">{label}</span>
    <span className="settings-field-control compact-controls">{children}</span>
  </Row>;
}
export function NameField({ value }: { value?: string }) {
  return <Field label="Name"><Input name="name" defaultValue={value} maxLength={200} required autoFocus /></Field>;
}
export function Choice({ label, items, empty, onValueChange, ...props }: Omit<PillPickerProps, 'ariaLabel' | 'options' | 'onChange' | 'variant'> & { label: string; items: (Named & { icon?: ReactNode })[]; empty?: string; onValueChange?: (value: string) => void }) {
  const placeholder = empty || `Choose ${label.toLowerCase()}`;
  return <Field label={label}><PillPicker {...props} variant="field" ariaLabel={label}
    defaultValue={props.defaultValue ?? ''} required={props.required ?? !empty} onChange={onValueChange}
    options={[{ value: '', label: placeholder }, ...items.map(item => ({ value: item.id, label: item.name, icon: item.icon }))]} />
  </Field>;
}
export function FormActions({ busy, label = 'Save' }: { busy: boolean; label?: string }) {
  return <Button type="submit" disabled={busy} className="justify-self-start">{busy ? 'Saving…' : label}</Button>;
}
export function FormSection({ label, children, ...props }: ComponentPropsWithoutRef<'form'> & { label: string }) {
  return <SettingsSection label={label}><form aria-label={label} {...props} className={formClass}>{children}</form></SettingsSection>;
}
export const formClass = 'card-surface settings-form-card rounded-panel border bg-surface-subtle';
export const formValue = (form: FormData, key: string) => String(form.get(key) || '').trim();

/** People, Access and the organization pages reload together after one change, so their warnings share this id and show once. */
export const ADMIN_RELOAD_TOAST = 'admin:reload';
/** A saved change's reload failed, so the screen may be out of date. `subject` names what was not loaded; `failure`'s
 * server sentence is the description (`apps/studio/AGENTS.md`). */
export const reloadWarning = (subject: string, id: string, failure: unknown) =>
  toast.warning(`Changes saved, but the latest ${subject} could not be loaded. Refresh the page.`, { id, description: userMessage(failure) });
