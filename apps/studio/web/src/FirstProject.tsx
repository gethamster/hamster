import { useEffect, useRef, useState, type FormEvent } from 'react';
import { post } from './api';
import { userMessage } from './api-errors.mjs';
import { useAuth } from './auth/AuthBoundary';
import { sendOnboardingEvent } from './onboarding-beacon';
import { Field, formClass } from './admin/AdminControls';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';

export function FirstProject({ orgId, onCreated }: { orgId: string; onCreated: (id: string) => void }) {
  const { session, refresh } = useAuth();
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const created = useRef<string | null>(null);
  const canCreate = session.organizations.some(org => org.id === orgId && org.canManageOrganization);

  useEffect(() => {
    sendOnboardingEvent(canCreate ? 'first_project_viewed' : 'first_project_non_admin_blocked', { orgId });
  }, [canCreate, orgId]);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy || !name.trim()) return;
    setBusy(true);
    setError('');
    try {
      if (!created.current) {
        const project = await post<{ id: string }>(`/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects`, { name: name.trim() });
        created.current = project.id;
      }
      onCreated(created.current);
      await refresh();
    } catch (failure) {
      setError(userMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  return <PageContent width="conversation">
    <PageHeader title={canCreate ? 'Create your first project' : 'No projects available'} />
    {canCreate ? <form onSubmit={submit} className={formClass} aria-busy={busy}>
      <Field label="Name"><Input name="name" autoFocus required maxLength={200} value={name}
        disabled={busy || !!created.current} aria-describedby={error ? 'first-project-error' : undefined}
        onChange={event => setName(event.target.value)} /></Field>
      {error && <p id="first-project-error" role="alert" className="text-sm text-destructive">{error}</p>}
      <Button type="submit" className="justify-self-start" disabled={busy || !name.trim()}>
        {busy ? (created.current ? 'Opening…' : 'Creating…') : created.current ? 'Continue' : 'Create'}
      </Button>
    </form> : <p>Ask an admin of this instance to create a project or give you access to one.</p>}
  </PageContent>;
}
