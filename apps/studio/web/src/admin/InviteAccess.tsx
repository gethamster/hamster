import { useId, useState, type FormEvent, type ReactNode } from 'react';
import { request } from '@/api';
import { userMessage } from '@/api-errors.mjs';
import { SettingsActions, SettingsSection, settingsFormClass } from '@/components/SettingsSection';
import { Checkbox } from '@/components/ui/checkbox';
import { Textarea } from '@/components/ui/textarea';
import { Button } from '@/components/ui/button';
import { PillPicker } from '@/components/PillPicker';
import { Field } from './AdminControls';

/** The access an invitation grants, as Studio lists it: every project, or the named ones. */
export type InvitationAccess = {
  scope: 'workspace' | 'projects';
  role: string;
  projects: { projectId: string; name: string }[];
};

/** What an invitation form sends: project IDs (none for every project), role and note. */
export type InviteTerms = { projects: string[]; role: string; note: string };

/** A project an invitation can name. */
export type InviteProject = { id: string; name: string; archived?: boolean };

export const INVITE_ROLES = [
  { value: 'Contributor', label: 'Contributor', description: 'Works in the project: threads, knowledge and changes' },
  { value: 'Read only', label: 'Read only', description: 'Reads and comments, changes nothing' },
  { value: 'Admin', label: 'Admin', description: 'Everything, on every project, including access' },
];

/** Most addresses one invitation form takes, as the server does. */
export const MAX_INVITE_EMAILS = 50;

/** The addresses in pasted text, separated by commas, semicolons, spaces or new lines, each once. */
export function parseEmails(text: string): string[] {
  const seen = new Set<string>();
  const emails: string[] = [];
  for (const part of text.split(/[\s,;]+/)) {
    const email = part.trim().replace(/^<|>$/g, '');
    if (!email || seen.has(email.toLowerCase())) continue;
    seen.add(email.toLowerCase());
    emails.push(email);
  }
  return emails;
}

/** "Every project · Contributor" or "Descubre, Atlas · Read only". */
export function accessSummary(access: InvitationAccess | null | undefined): string {
  if (!access) return 'Every project · Contributor';
  const where = access.scope === 'projects' && access.projects.length
    ? access.projects.map(project => project.name).join(', ')
    : 'Every project';
  return `${where} · ${access.role}`;
}

/** The projects an invitation form lists: every open one, and an archived one among `kept`, so it can be taken off. */
export const invitableProjects = (projects: InviteProject[], kept: string[]) => projects.filter(project => !project.archived || kept.includes(project.id));

/** Why the form can't be saved while an archived project is ticked. */
export function ArchivedProjectsReason({ id }: { id?: string }) {
  return <p id={id} className="m-0 text-muted-foreground">Remove archived projects from this invitation or restore them in <a className="underline underline-offset-4" href="#settings/projects">Projects</a>.</p>;
}

/** The role, projects and note of an invitation. With `project`, the invitation is for that project only and the
 * project list is not shown. Admin is offered only for the workspace: an Admin has every project. */
export function InviteAccessFields({ value, onChange, projects, project, projectsReason, disabled }: {
  value: InviteTerms; onChange: (value: InviteTerms) => void; projects: InviteProject[]; project?: InviteProject; projectsReason?: ReactNode; disabled?: boolean;
}) {
  const noteId = useId();
  const roles = project || value.projects.length ? INVITE_ROLES.filter(role => role.value !== 'Admin') : INVITE_ROLES;
  const toggle = (id: string, checked: boolean) => {
    const next = checked ? [...value.projects, id] : value.projects.filter(item => item !== id);
    onChange({ ...value, projects: next, role: next.length && value.role === 'Admin' ? 'Contributor' : value.role });
  };
  return <>
    <Field label="Role">
      <PillPicker variant="field" ariaLabel="Role" value={value.role} disabled={disabled}
        options={roles} onChange={role => onChange({ ...value, role })} />
    </Field>
    {!project && projects.length > 0 && <fieldset className="grid min-w-0 gap-2 px-(--card-inset) py-3 text-sm" disabled={disabled}>
      <legend className="mb-2">Projects</legend>
      <p className="m-0 text-muted-foreground">{value.projects.length
        ? 'They join only the projects you choose and do not see any other.'
        : 'None chosen: they join every project.'}</p>
      <div className="grid gap-2 sm:grid-cols-2">
        {projects.map(item => <label key={item.id} className="flex min-w-0 items-start gap-2">
          <Checkbox className="mt-0.5" checked={value.projects.includes(item.id)} onCheckedChange={checked => toggle(item.id, checked === true)}
            disabled={disabled || value.role === 'Admin'} aria-label={`Invite to ${item.name}`} />
          <span className="min-w-0 wrap-anywhere">{item.name}{item.archived && ' · Archived'}</span>
        </label>)}
      </div>
      {projectsReason}
    </fieldset>}
    <div className="grid min-w-0 gap-2 px-(--card-inset) py-3 text-sm">
      <label htmlFor={noteId}>Note (optional)</label>
      <Textarea id={noteId} value={value.note} maxLength={1000} rows={2} disabled={disabled}
        placeholder="A few words for them, in any language"
        onChange={event => onChange({ ...value, note: event.target.value })} />
      <p className="m-0 text-muted-foreground">They see it when they first sign in.</p>
    </div>
  </>;
}

/** Change a pending invitation's projects, role and note before the person accepts. A project archived since the
 * invitation was sent stays listed, because the server refuses to save the invitation until it is taken off. */
export function InvitationAccessEditor({ label, access, note, projects, busy, onSave, onCancel }: {
  label: string; access: InvitationAccess | null | undefined; note?: string | null; projects: InviteProject[]; busy: boolean;
  onSave: (terms: InviteTerms) => void; onCancel: () => void;
}) {
  const [terms, setTerms] = useState<InviteTerms>({
    projects: access?.scope === 'projects' ? access.projects.map(project => project.projectId) : [],
    role: access?.role ?? 'Contributor',
    note: note ?? '',
  });
  const reasonId = useId();
  const named = access?.scope === 'projects' ? access.projects.map(project => project.projectId) : [];
  const listed = invitableProjects(projects, [...named, ...terms.projects]);
  const blocked = listed.some(project => project.archived && terms.projects.includes(project.id));
  return <section aria-label={label} className="grid gap-2">
    <InviteAccessFields value={terms} onChange={setTerms} projects={listed} disabled={busy}
      projectsReason={blocked && <ArchivedProjectsReason id={reasonId} />} />
    <div className="flex flex-wrap gap-2 px-(--card-inset)">
      <Button size="sm" disabled={busy || blocked} aria-describedby={blocked ? reasonId : undefined} onClick={() => onSave(terms)}>Save access</Button>
      <Button size="sm" variant="secondary" disabled={busy} onClick={onCancel}>Cancel</Button>
    </div>
  </section>;
}

/** Invite people to one project from its Access page: they join that project only, with the chosen role. Each
 * address is invited on its own; the summary says which were not and why. */
export function ProjectInvite({ orgId, project, onDone }: { orgId: string; project: InviteProject; onDone: () => void }) {
  const emailsId = useId();
  const [emails, setEmails] = useState('');
  const [terms, setTerms] = useState<InviteTerms>({ projects: [project.id], role: 'Contributor', note: '' });
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ tone: 'status' | 'alert'; text: string } | null>(null);
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const list = parseEmails(emails);
    if (!list.length || list.length > MAX_INVITE_EMAILS) {
      setResult({ tone: 'alert', text: list.length ? `Invite at most ${MAX_INVITE_EMAILS} people at once.` : 'Enter an email address.' });
      return;
    }
    setBusy(true); setResult(null);
    const failed: string[] = [];
    let sent = 0;
    for (const email of list) {
      try {
        const answer = await request<{ sent?: boolean }>(`/api/v1/identity/${encodeURIComponent(orgId)}/invitations`, {
          method: 'POST', body: JSON.stringify({ email, projects: [project.id], role: terms.role, note: terms.note }),
        });
        if (answer.sent) sent += 1; else failed.push(`${email}: this instance sends no email, so invite it from Settings > People for its link`);
      } catch (failure) {
        failed.push(`${email}: ${userMessage(failure)}`);
      }
    }
    setBusy(false);
    if (!failed.length) { setEmails(''); setTerms({ ...terms, note: '' }); }
    setResult(failed.length
      ? { tone: 'alert', text: `Invited ${sent} of ${list.length} to ${project.name}. Not invited: ${failed.join('; ')}` }
      : { tone: 'status', text: `Invited ${sent} ${sent === 1 ? 'person' : 'people'} to ${project.name}. They see only this project.` });
    if (sent) onDone();
  }
  return <SettingsSection label={`Invite people to ${project.name}`}>
    <form aria-label={`Invite people to ${project.name}`} onSubmit={event => void submit(event)} className={settingsFormClass}>
      <fieldset className="grid min-w-0 gap-3" disabled={busy}>
        <div className="grid min-w-0 gap-2 px-(--card-inset) py-3 text-sm">
          <label htmlFor={emailsId}>Email addresses</label>
          <Textarea id={emailsId} value={emails} rows={2} autoComplete="off" required
            placeholder="ana@example.com, li@example.com" onChange={event => setEmails(event.target.value)} />
          <p className="m-0 text-muted-foreground">Paste one or many. They join {project.name} only and do not see other projects.</p>
        </div>
        <InviteAccessFields value={terms} onChange={setTerms} projects={[]} project={project} disabled={busy} />
        {result && <p role={result.tone} className={result.tone === 'alert' ? 'px-(--card-inset) text-sm text-destructive' : 'px-(--card-inset) text-sm'}>{result.text}</p>}
        <SettingsActions busy={busy} submitLabel="Invite" />
      </fieldset>
    </form>
  </SettingsSection>;
}
