import type { ComponentPropsWithoutRef, ReactNode } from 'react';
import { Input } from '@/components/ui/input';
import { SettingsActions, SettingsField, SettingsSection, settingsFormClass } from '@/components/SettingsSection';
import { toast } from '@/components/ui/sonner';
import { userMessage } from '../api-errors.mjs';

/** An editable setting in a form card (`SettingsField`). */
export const Field = SettingsField;
export function NameField({ value }: { value?: string }) {
  return <Field label="Name"><Input name="name" defaultValue={value} maxLength={200} required autoFocus /></Field>;
}
export { Choice } from '@/components/Choice';

export function FormActions({ busy, label = 'Save' }: { busy: boolean; label?: string }) {
  return <SettingsActions busy={busy} submitLabel={label} />;
}
export function FormSection({ label, children, ...props }: ComponentPropsWithoutRef<'form'> & { label: string }) {
  return <SettingsSection label={label}><form aria-label={label} {...props} className={formClass}>{children}</form></SettingsSection>;
}
export const formClass = settingsFormClass;
export const formValue = (form: FormData, key: string) => String(form.get(key) || '').trim();

/** People, Access and the organization pages reload together after one change, so their warnings share this id and show once. */
export const ADMIN_RELOAD_TOAST = 'admin:reload';
/** A saved change's reload failed, so the screen may be out of date. `subject` names what was not loaded; `failure`'s
 * server sentence is the description (`apps/studio/AGENTS.md`). */
export const reloadWarning = (subject: string, id: string, failure: unknown) =>
  toast.warning(`Changes saved, but the latest ${subject} could not be loaded. Refresh the page.`, { id, description: userMessage(failure) });
