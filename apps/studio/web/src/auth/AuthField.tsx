import { useId, useState, type ComponentProps, type ReactNode } from 'react';
import { Eye, EyeOff, type LucideIcon } from 'lucide-react';
import { cn } from 'cn';
import { Button } from '../components/ui/button';
import { Input } from '../components/ui/input';

/** A sign-in form field: label above a full-width pill input, with an optional
 *  label-row action (such as "Forgot password?") and help or
 *  error text under the input. Password fields get a show/hide toggle. */
export function AuthField({ label, action, hint, hintError = false, type, className, ...input }: Omit<ComponentProps<'input'>, 'id' | 'aria-describedby'> & {
  label: string;
  action?: ReactNode;
  hint?: ReactNode;
  hintError?: boolean;
}) {
  const id = useId(), hintId = `${id}-hint`;
  const [revealed, setRevealed] = useState(false);
  const password = type === 'password';
  // The action follows the input in the DOM so Tab reaches the field first; the grid lifts it onto the label row.
  return <div className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-2">
    <label htmlFor={id} className="col-start-1 row-start-1 text-sm font-medium">{label}</label>
    <div className="relative col-span-2 row-start-2">
      <Input id={id} type={password && revealed ? 'text' : type} aria-describedby={hint ? hintId : undefined}
        aria-invalid={hintError || undefined}
        className={cn('h-(--height-control-lg) rounded-full px-3', password && 'pr-10', className)} {...input} />
      {password && <span className="absolute inset-y-0 right-1 flex items-center">
        <Button type="button" variant="ghost" size="icon-sm" className="text-muted-foreground" aria-label={`${revealed ? 'Hide' : 'Show'} ${label.toLowerCase()}`} onClick={() => setRevealed(value => !value)}>
          {revealed ? <EyeOff aria-hidden="true" /> : <Eye aria-hidden="true" />}
        </Button>
      </span>}
    </div>
    {action && <div className="col-start-2 row-start-1 flex">{action}</div>}
    {hint && <p id={hintId} role={hintError ? 'alert' : undefined} className={cn('col-span-2 text-xs', hintError ? 'text-destructive' : 'text-muted-foreground')}>{hint}</p>}
  </div>;
}

/** A form-level message under the heading: a failed sign-in, an expired session or a sent link. */
export function AuthMessage({ id, tone, icon: Icon, children }: { id?: string; tone: 'error' | 'warning' | 'notice'; icon: LucideIcon; children: ReactNode }) {
  const toneClass = tone === 'error'
    ? 'border border-destructive/25 bg-destructive-surface text-destructive'
    : tone === 'warning'
      ? 'border border-warning/35 bg-warning/10 text-foreground'
      : 'bg-surface-subtle';
  return <p id={id} role={tone === 'error' ? 'alert' : 'status'} className={cn('flex items-start gap-2 rounded-lg px-3 py-2.5 text-sm', toneClass)}>
    <Icon aria-hidden="true" className={cn('mt-0.5 size-4 shrink-0', tone === 'warning' && 'text-warning')} />
    <span className="min-w-0 break-words">{children}</span>
  </p>;
}
