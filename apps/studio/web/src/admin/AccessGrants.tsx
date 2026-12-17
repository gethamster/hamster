import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { cn } from 'cn';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { NativeSelect } from '@/components/ui/native-select';
import { Popover, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from '@/components/ui/popover';
import { Switch } from '@/components/ui/switch';
import { SettingsStatus } from '@/components/SettingsSection';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { accessSummary, filterGrants, groupGrants, isExpired, roleLabel, roleOptions } from './access-grants.mjs';
import type { Grant } from './admin-types';

type Subject = { name: string; email: string; isGroup: boolean };

/** Who has access to a project: one row group per person or group, filters above, totals below. Only a direct grant
 * the viewer may revoke gets a Revoke button, which confirms in a popover anchored to it. */
export function AccessGrants({ grants, name, email, scope, busy, onRevoke }: {
  grants: Grant[];
  name: (grant: Grant) => string;
  email: (grant: Grant) => string | null | undefined;
  scope: (grant: Grant) => string;
  busy: boolean;
  onRevoke: (grant: Grant) => Promise<boolean>;
}) {
  const [showInherited, setShowInherited] = useState(true);
  const [role, setRole] = useState('');
  const switchId = useId();
  const region = useRef<HTMLDivElement>(null);
  // The revoked row unmounts with its button, so focus moves to the table rather than dropping to the page.
  const revoke = async (grant: Grant) => { const done = await onRevoke(grant); if (done) region.current?.focus(); return done; };
  const roles = useMemo(() => roleOptions(filterGrants(grants, { showInherited, role: '' })), [grants, showInherited]);
  const activeRole = roles.includes(role) ? role : '';
  const shown = filterGrants(grants, { showInherited, role: activeRole });
  const groups = groupGrants(shown, { name, email });
  // With no grants the region stays mounted, so focus after revoking the last one still has a place to land.
  if (!grants.length) return <div ref={region} tabIndex={-1} className="outline-none"><SettingsStatus label="No direct or inherited assignments." /></div>;
  return <div ref={region} tabIndex={-1} className="grid gap-2 outline-none">
    <div className="flex flex-wrap items-center gap-x-4 gap-y-2 px-(--card-inset)">
      <div className="flex items-center gap-2">
        <Switch id={switchId} size="sm" checked={showInherited} onCheckedChange={setShowInherited} />
        <Label htmlFor={switchId} className="text-sm font-normal">Show inherited</Label>
      </div>
      <NativeSelect size="sm" aria-label="Filter by role" value={activeRole} onChange={event => setRole(event.target.value)}>
        <option value="">All roles</option>
        {roles.map(item => <option key={item} value={item}>{item}</option>)}
      </NativeSelect>
    </div>
    {/* The same card as the Settings rows above it: hairline border, panel radius, subtle fill, rows inset from its edge. */}
    <div className="card-surface overflow-hidden rounded-panel border bg-surface-subtle">
    <Table aria-label="Who has access" surface="plain" responsive="stacked">
      <TableHeader className="bg-surface-subtle!"><TableRow className="[&>th]:h-9 [&>th]:text-xs">
        <TableHead className="pl-(--card-inset)">Person</TableHead><TableHead>Access</TableHead><TableHead>Expires</TableHead><TableHead aria-label="Actions" className="w-0 pr-(--card-inset)" />
      </TableRow></TableHeader>
      {!groups.length && <TableBody><TableRow><TableCell colSpan={4} className="px-(--card-inset) text-muted-foreground">No access matches these filters.</TableCell></TableRow></TableBody>}
      {groups.map((group, index) => <TableBody key={group.key}>
        {group.grants.map((grant, row) => <TableRow key={grant.id}
          className={cn('[&>td]:border-b-border/50 group-data-[responsive=stacked]/table:@max-xl/table:px-(--card-inset)',
            row === 0 && index > 0 && '[&>*]:border-t [&>*]:border-t-border group-data-[responsive=stacked]/table:@max-xl/table:border-t! group-data-[responsive=stacked]/table:@max-xl/table:border-t-border group-data-[responsive=stacked]/table:@max-xl/table:[&>*]:border-t-0')}>
          {row === 0 && <TableHead scope="rowgroup" rowSpan={group.grants.length}
            className="border-b-0! pl-(--card-inset) align-top font-normal text-foreground group-data-[responsive=stacked]/table:@max-xl/table:h-auto group-data-[responsive=stacked]/table:@max-xl/table:w-full group-data-[responsive=stacked]/table:@max-xl/table:p-0"><SubjectCell subject={group} /></TableHead>}
          <TableCell>
            {/* Stacked rows lose the row span: a later grant of the same person names them again. */}
            {row > 0 && <span aria-hidden="true" className="hidden text-xs text-muted-foreground group-data-[responsive=stacked]/table:@max-xl/table:block">{group.name}</span>}
            <AccessCell grant={grant} scope={scope(grant)} />
          </TableCell>
          <TableCell className="whitespace-nowrap"><ExpiresCell value={grant.expires_at} /></TableCell>
          <TableCell className="w-0 pr-(--card-inset) group-data-[responsive=stacked]/table:@max-xl/table:w-auto group-data-[responsive=stacked]/table:@max-xl/table:pr-0">{grant.depth === 0 && grant.canRevoke && <RevokeGrant grant={grant} subject={group.name} busy={busy} onRevoke={revoke} />}</TableCell>
        </TableRow>)}
      </TableBody>)}
    </Table>
    </div>
    <p aria-live="polite" className="m-0 px-(--card-inset) text-xs text-muted-foreground">{accessSummary(grants, shown.length)}</p>
  </div>;
}

function SubjectCell({ subject }: { subject: Subject }) {
  return <div className="grid min-w-0 gap-0.5">
    <span className="flex min-w-0 items-center gap-2">
      <span className="min-w-0 truncate font-medium" title={subject.name}>{subject.name}</span>
      {subject.isGroup && <Badge variant="outline">Group</Badge>}
    </span>
    {subject.email && <span className="min-w-0 truncate text-xs text-muted-foreground" title={subject.email}>{subject.email}</span>}
  </div>;
}

function AccessCell({ grant, scope }: { grant: Grant; scope: string }) {
  const role = roleLabel(grant.roleName);
  const inherited = grant.depth > 0;
  return <div className="flex min-w-0 flex-wrap items-center gap-1.5">
    <Badge variant={inherited ? 'outline' : 'secondary'}
      className={cn(inherited && 'border-dashed text-muted-foreground', role === 'Admin' && 'border-info/30 bg-info/10 text-info')}>{role}</Badge>
    {grant.effect === 'deny' && <Badge variant="destructive">Denied</Badge>}
    {grant.delegable && <Badge variant="outline">May share</Badge>}
    {inherited && <span className="min-w-0 truncate text-xs text-muted-foreground" title={`Inherited from ${scope}`}>
      <span aria-hidden="true">↳ </span><span className="sr-only">Inherited from </span>{scope}
    </span>}
  </div>;
}

function ExpiresCell({ value }: { value?: string | null }) {
  // Stacked rows hide the column headings, so the words that name the value show there.
  const stacked = 'group-data-[responsive=stacked]/table:@max-xl/table:not-sr-only';
  if (!value) return <><span aria-hidden="true" className="text-muted-foreground group-data-[responsive=stacked]/table:@max-xl/table:hidden">—</span><span className={cn('sr-only text-muted-foreground', stacked)}>No expiry</span></>;
  const expired = isExpired({ expires_at: value });
  return <time dateTime={value} title={new Date(value).toLocaleString()} className={cn(expired && 'text-destructive')}>
    <span className={cn('sr-only', stacked)}>{expired ? 'Expired ' : 'Expires '}</span>{new Date(value).toLocaleDateString()}
  </time>;
}

/** A plain Revoke button that confirms in a popover anchored to it. Escape and Cancel return focus to the button;
 * a click outside or a scroll closes it. */
function RevokeGrant({ grant, subject, busy, onRevoke }: { grant: Grant; subject: string; busy: boolean; onRevoke: (grant: Grant) => Promise<boolean> }) {
  const [open, setOpen] = useState(false);
  const cancel = useRef<HTMLButtonElement>(null);
  const popup = useRef<HTMLDivElement>(null);
  const scrolled = useRef(false);
  const [pending, setPending] = useState(false);
  // Revoking a denial gives access back, so its name says denial.
  const role = `${roleLabel(grant.roleName)}${grant.effect === 'deny' ? ' denial' : ''}`;
  useEffect(() => {
    if (!open) return;
    scrolled.current = false;
    const close = (event: Event) => {
      if (event.target instanceof Node && popup.current?.contains(event.target)) return;
      scrolled.current = true;
      setOpen(false);
    };
    window.addEventListener('scroll', close, { capture: true, passive: true });
    return () => window.removeEventListener('scroll', close, { capture: true });
  }, [open]);
  return <Popover open={open} onOpenChange={setOpen}>
    <PopoverTrigger aria-label={`Revoke ${role} for ${subject}`} disabled={busy && !open} render={<Button size="sm" variant="ghost"
      className={cn('text-muted-foreground group-hover/row:text-foreground [@media(hover:none)]:text-foreground',
        'hover:bg-destructive-surface hover:text-destructive focus-visible:bg-destructive-surface focus-visible:text-destructive aria-expanded:bg-destructive-surface aria-expanded:text-destructive')} />}>
      Revoke
    </PopoverTrigger>
    <PopoverContent ref={popup} side="bottom" align="end" className="w-64" initialFocus={cancel} finalFocus={() => !scrolled.current}>
      <PopoverHeader>
        <PopoverTitle>{`Revoke ${role} for ${subject}?`}</PopoverTitle>
        <PopoverDescription>You cannot undo this.</PopoverDescription>
      </PopoverHeader>
      <div className="flex justify-end gap-2">
        <Button ref={cancel} size="sm" variant="secondary" onClick={() => setOpen(false)}>Cancel</Button>
        <Button size="sm" variant="destructive" disabled={busy || pending} focusableWhenDisabled onClick={async () => {
          if (pending) return;
          setPending(true);
          try { if (await onRevoke(grant)) setOpen(false); } finally { setPending(false); }
        }}>{pending ? 'Revoking…' : 'Revoke'}</Button>
      </div>
    </PopoverContent>
  </Popover>;
}
