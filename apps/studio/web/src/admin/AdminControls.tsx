import type { ReactNode } from 'react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PillPicker, type PillPickerProps } from '@/components/PillPicker';
import type { Named } from './admin-types';

export function Field({ label, children }: { label: string; children: ReactNode }) {
  return <label className="grid gap-1.5 text-sm">{label}{children}</label>;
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
export function Empty({ children }: { children: ReactNode }) {
  return <p className="py-5 text-sm text-muted-foreground">{children}</p>;
}
export const formClass = 'card-surface settings-form-card grid gap-4';
export const formValue = (form: FormData, key: string) => String(form.get(key) || '').trim();
