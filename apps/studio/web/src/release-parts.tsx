import type { ReactNode } from 'react';
import { CircleAlert, TriangleAlert } from 'lucide-react';
import { cn } from 'cn';
import { Alert } from './components/ui/alert';
import { StatusPill } from './components/StatusPill';
import { changeLabel, changeTone } from './change-labels.mjs';
import type { ReleaseChange } from './release-changes';

/** A notice on the Releases page: a failure (`alert`) or a state the reader should know (`status`), with an optional
 * step at its end. */
export function ReleaseNotice({ children, action, role = 'alert', tone }: { children: ReactNode; action?: ReactNode; role?: 'alert' | 'status'; tone?: 'destructive' | 'warning' | 'default' }) {
  const resolvedTone = tone ?? (role === 'alert' ? 'destructive' : 'default');
  const Icon = resolvedTone === 'destructive' ? CircleAlert : resolvedTone === 'warning' ? TriangleAlert : null;
  return <Alert role={role} variant={resolvedTone}
    className="flex flex-wrap items-start justify-between gap-3 px-3 py-2.5">
    <div className="flex min-w-0 flex-1 items-start gap-2">
      {Icon && <Icon aria-hidden="true" className={cn('mt-0.5 size-4 shrink-0', resolvedTone === 'warning' && 'text-warning')} />}
      <div className="min-w-0 flex-1 wrap-anywhere">{children}</div>
    </div>
    {action && <div className="shrink-0 text-foreground">{action}</div>}
  </Alert>;
}

/** A change's state in words, with the thread page's dot: waiting on a person, stuck, landed or ended. */
export function ChangeStatus({ change }: { change: Pick<ReleaseChange, 'state' | 'checksWait'> }) {
  return <StatusPill tone={changeTone(change) ?? undefined}>{changeLabel(change)}</StatusPill>;
}

/** One line of facts under a title (repository, branch, author, commit), each kept whole and the line wrapping
 * between them. */
export function MetaLine({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn('flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground [&>*]:min-w-0 [&>*]:wrap-anywhere', className)}>{children}</div>;
}

/** A short commit id in the mono face, with the whole id on hover. */
export function CommitId({ sha, length = 7, className }: { sha: string; length?: number; className?: string }) {
  return <code className={cn('font-mono text-xs text-muted-foreground', className)} title={sha}>{sha.slice(0, length)}</code>;
}

/** A detail view's heading row: the title block, then its state and actions, which drop under the title on a phone. */
export function DetailHeader({ children, actions, label }: { children: ReactNode; actions?: ReactNode; label?: string }) {
  return <header aria-label={label} className="flex flex-wrap items-start justify-between gap-x-4 gap-y-3">
    <div className="grid min-w-0 flex-1 basis-80 gap-1.5">{children}</div>
    {actions && <div className="flex flex-wrap items-center gap-2 max-sm:w-full sm:ml-auto [&>:last-child]:max-sm:ml-auto">{actions}</div>}
  </header>;
}

/** A detail view's title. */
export function DetailTitle({ children }: { children: ReactNode }) {
  return <h2 className="m-0 text-heading font-semibold wrap-anywhere">{children}</h2>;
}

/** A small section heading inside a detail view. */
export function SectionTitle({ children, as: Tag = 'h3' }: { children: ReactNode; as?: 'h2' | 'h3' }) {
  return <Tag className="m-0 text-sm font-medium wrap-anywhere">{children}</Tag>;
}

/** A detail view on the Releases page: a change review, a build, imported source. */
export function ReleaseDetail({ children, label }: { children: ReactNode; label: string }) {
  return <section aria-label={label} className="grid min-w-0 gap-5 [&>*]:min-w-0">{children}</section>;
}
