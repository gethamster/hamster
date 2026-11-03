import type { ReactNode, SelectHTMLAttributes } from 'react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import type { Named } from './admin-types';

export function Field({ label, children }: { label: string; children: ReactNode }) {
  return <label className="grid gap-1.5 text-sm">{label}{children}</label>;
}
export function NameField({ value }: { value?: string }) {
  return <Field label="Name"><Input name="name" defaultValue={value} maxLength={200} required autoFocus /></Field>;
}
export function Choice({ label, items, empty, ...props }: SelectHTMLAttributes<HTMLSelectElement> & { label: string; items: Named[]; empty?: string }) {
  return <Field label={label}><select {...props} className="min-h-8 w-full min-w-0 rounded-full border border-input bg-[var(--surface-control)] px-2.5 text-sm" required={props.required ?? !empty}>
    <option value="">{empty || `Choose ${label.toLowerCase()}`}</option>
    {items.map(item => <option value={item.id} key={item.id}>{item.name}</option>)}
  </select></Field>;
}
export function FormActions({ busy, label = 'Save' }: { busy: boolean; label?: string }) {
  return <Button type="submit" disabled={busy} className="justify-self-start">{busy ? 'Saving…' : label}</Button>;
}
export function Empty({ children }: { children: ReactNode }) {
  return <p className="py-5 text-sm text-muted-foreground">{children}</p>;
}
export const formClass = 'card-surface settings-form-card grid gap-4';
export const formValue = (form: FormData, key: string) => String(form.get(key) || '').trim();
