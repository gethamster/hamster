import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react';
import { ApiError, request } from '@/api';
import { Reauthenticate } from '@/auth/Reauthenticate';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PageTabs } from '@/components/PageTabs';
import { Choice, Field, formClass } from './AdminControls';

type Member = { id: string; name: string; email?: string; active: boolean; recovery: boolean; subject?: string };
type IdentityData = {
  issuer: string; mode: string; users: Member[]; providers: { id: string; name: string }[];
  invitations: { id: string; subject: string; expiresAt?: string }[];
  capabilities?: { manageIdentity: boolean };
};
export function IdentitySettings({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const [reauthenticate, setReauthenticate] = useState(false);
  const [tab, setTab] = useState<'members' | 'invitations' | 'accounts' | 'sign-in'>('members');
  const [data, setData] = useState<IdentityData | null>(null), [error, setError] = useState(''), [notice, setNotice] = useState(''), [busy, setBusy] = useState(false);
  const [privateLink, setPrivateLink] = useState<{ label: string; url: string } | null>(null);
  const [invitationKind, setInvitationKind] = useState<'existing' | 'new'>('existing');
  const operating = useRef(false), alive = useRef(true);
  const base = `/api/v1/identity/${encodeURIComponent(orgId)}`;
  const refresh = useCallback(async () => { const value = await request<IdentityData>(base); if (alive.current) setData(value); }, [base]);
  useEffect(() => {
    alive.current = true;
    void refresh().catch(e => { if (alive.current) setError(e instanceof Error ? e.message : 'Identity settings could not be loaded.'); });
    return () => { alive.current = false; };
  }, [refresh]);
  async function act(work: () => Promise<void>) {
    if (operating.current) return;
    operating.current = true; setBusy(true); setError(''); setNotice(''); setPrivateLink(null);
    try { await work(); await refresh(); }
    catch (e) { if (alive.current) { setError(e instanceof Error ? e.message : 'The change could not be completed.'); if (e instanceof ApiError && e.code === 'reauthentication_required') setReauthenticate(true); } }
    finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  function createAccount(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    void act(async () => {
      await request(`${base}/users`, { method: 'POST', body: JSON.stringify({ name: values.get('name'), email: values.get('email'), password: values.get('password'), recovery: values.get('recovery') === 'on' }) });
      form.reset(); if (alive.current) setNotice('Account created. The user can sign in with their initial password.');
    });
  }
  function invite(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    void act(async () => {
      const createNew = invitationKind === 'new' && data?.capabilities?.manageIdentity === true && data.mode !== 'hosted';
      const result = await request<{ signInUrl: string }>(`${base}/invitations`, { method: 'POST', body: JSON.stringify({ name: values.get('name'), subject: createNew ? undefined : values.get('subject'), email: createNew ? values.get('email') : undefined }) });
      form.reset(); if (alive.current) { setPrivateLink({ label: 'Invitation link', url: result.signInUrl }); setNotice('Invitation created. Share the link privately with the invited member.'); }
    });
  }
  function addProvider(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    void act(async () => {
      await request(`${base}/providers`, { method: 'POST', body: JSON.stringify(Object.fromEntries(['name', 'issuer', 'clientId', 'clientSecret'].map(key => [key, values.get(key)]))) });
      form.reset(); if (alive.current) setNotice('Single sign-on provider added.');
    });
  }
  const manageIdentity = data?.capabilities?.manageIdentity === true;
  return <section className="grid w-full min-w-0 gap-6">
    <PanelContentHeader title="Identity" />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate />}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading identity settings…</p>}
    {!data && error && <Button variant="secondary" className="justify-self-start" onClick={() => void act(refresh)}>Try again</Button>}
    {privateLink && <div className="grid gap-3 rounded-lg border border-border p-4">
      <Field label={privateLink.label}><Input readOnly value={privateLink.url} onFocus={e => e.currentTarget.select()} autoComplete="off" /></Field>
      <p className="text-sm text-muted-foreground">This link grants account access. Share it only with its intended recipient.</p>
      <Button variant="ghost" className="justify-self-start" onClick={() => setPrivateLink(null)}>Hide link</Button>
    </div>}
    {data && <>
      <PageTabs variant="tabs" ariaLabel="Identity sections" value={tab} onChange={setTab} items={[
        { value: 'members', label: 'Members' }, { value: 'invitations', label: 'Invitations' },
        ...(manageIdentity ? [{ value: 'accounts' as const, label: 'Accounts' }] : []), { value: 'sign-in', label: 'Sign-in' },
      ]}>
      {tab === 'members' && <section className="grid gap-3" aria-labelledby="identity-members-heading">
        <h3 id="identity-members-heading" className="text-sm font-medium">Organization members</h3>
        <p className="text-sm text-muted-foreground">Suspending a membership removes access to this organization. The person’s identity account stays active.</p>
        {data.users.length === 0 && <p className="text-sm text-muted-foreground">No members.</p>}
        {data.users.map(user => <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border p-3" key={user.id}>
          <div className="min-w-0"><p className="text-sm font-medium">{user.name}{user.recovery ? ' · Recovery account' : ''}</p><p className="break-all text-xs text-muted-foreground">{user.email || user.subject}</p><p className="text-xs text-muted-foreground">{user.active ? 'Active membership' : 'Suspended membership'}</p></div>
          <div className="flex flex-wrap gap-2">
            {manageIdentity && user.subject && user.active && <Button variant="secondary" disabled={busy} onClick={() => void act(async () => {
              const value = await request<{ recoveryUrl: string }>(`${base}/users/${encodeURIComponent(user.id)}/recovery`, { method: 'POST', body: '{}' });
              if (alive.current) setPrivateLink({ label: `Recovery link for ${user.name}`, url: value.recoveryUrl });
            })}>Issue recovery link</Button>}
            <Button variant="secondary" disabled={busy || user.id === session.user.id} onClick={() => void act(async () => {
              await request(`${base}/users/${encodeURIComponent(user.id)}/active`, { method: 'POST', body: JSON.stringify({ active: !user.active }) });
              if (alive.current) setNotice(user.active ? `Membership suspended for ${user.name}.` : `Membership restored for ${user.name}.`);
            })}>{user.active ? 'Suspend membership' : 'Restore membership'}</Button>
          </div>
        </div>)}
      </section>}
      {tab === 'invitations' && <>
      <form className={formClass} onSubmit={invite} aria-label="Invite a member">
        <h3 className="text-sm font-medium">Invite a member</h3>
        <fieldset className="grid min-w-0 gap-3" disabled={busy}>
          {manageIdentity && data.mode !== 'hosted' && <Choice label="Identity" value={invitationKind} disabled={busy} onValueChange={value => setInvitationKind(value as 'existing' | 'new')} items={[{ id: 'existing', name: 'Existing identity account' }, { id: 'new', name: 'Create a new identity account' }]} />}
          <Field label="Member name"><Input name="name" autoComplete="off" maxLength={200} required /></Field>
          {!(manageIdentity && data.mode !== 'hosted' && invitationKind === 'new') ? <Field label="Identity user ID"><Input name="subject" autoComplete="off" required /></Field> : <Field label="Member email"><Input name="email" type="email" autoComplete="off" required /></Field>}
          <Button type="submit" className="justify-self-start">Create invitation</Button>
        </fieldset>
      </form>
      <section className="grid gap-3" aria-labelledby="identity-invitations-heading"><h3 id="identity-invitations-heading" className="text-sm font-medium">Pending invitations</h3>
        {!data.invitations?.length && <p className="text-sm text-muted-foreground">No pending invitations.</p>}
        {data.invitations?.map(invitation => <div key={invitation.id} className="flex flex-wrap items-center justify-between gap-3 text-sm"><div className="min-w-0"><p className="break-all">{invitation.subject}</p>{invitation.expiresAt && <p className="text-xs text-muted-foreground">Expires {new Date(invitation.expiresAt).toLocaleString()}</p>}</div><Button variant="secondary" disabled={busy} onClick={() => void act(async () => { await request(`${base}/invitations/${encodeURIComponent(invitation.id)}`, { method: 'DELETE' }); if (alive.current) setNotice('Invitation revoked.'); })}>Revoke invitation</Button></div>)}
      </section>
      </>}
      {tab === 'accounts' && manageIdentity && <form className={formClass} onSubmit={createAccount} aria-label="Create identity account">
        <h3 className="text-sm font-medium">{data.mode === 'hosted' ? 'Create a recovery account' : 'Create an account'}</h3>
        <fieldset disabled={busy} className="grid min-w-0 gap-3">
          <Field label="Account name"><Input name="name" maxLength={200} autoComplete="off" required /></Field>
          <Field label="Account email"><Input name="email" type="email" autoComplete="off" required /></Field>
          <Field label="Initial password"><Input name="password" type="password" autoComplete="new-password" maxLength={1024} required /></Field>
          {data.mode === 'hosted' ? <><input type="hidden" name="recovery" value="on" /><p className="text-sm text-muted-foreground">Regular members sign in with single sign-on. This account provides recovery access.</p></> : <label className="flex items-center gap-2 text-sm"><input type="checkbox" name="recovery" />Designated recovery account</label>}
          <Button type="submit" className="justify-self-start">Create account</Button>
        </fieldset>
      </form>}
      {tab === 'sign-in' && <>
      <p className="break-all text-sm text-muted-foreground">Identity provider: {data.issuer}</p>
      <section className="grid gap-3" aria-labelledby="identity-providers-heading"><h3 id="identity-providers-heading" className="text-sm font-medium">Single sign-on providers</h3>
        {!data.providers.length && <p className="text-sm text-muted-foreground">No identity providers configured for this organization.</p>}
        {data.providers.map(provider => <p key={provider.id} className="text-sm">{provider.name}</p>)}
      </section>
      {manageIdentity && <form className="grid gap-3" onSubmit={addProvider} aria-label="Add single sign-on provider">
        <fieldset disabled={busy} className="grid min-w-0 gap-3">
          <Field label="Provider name"><Input name="name" maxLength={200} required /></Field>
          <Field label="OIDC issuer"><Input name="issuer" type="url" placeholder="https://identity.example.com" required /></Field>
          <Field label="OIDC client ID"><Input name="clientId" autoComplete="off" required /></Field>
          <Field label="OIDC client secret"><Input name="clientSecret" type="password" autoComplete="off" required /></Field>
          <Button type="submit" className="justify-self-start">Add OIDC provider</Button>
        </fieldset>
      </form>}
      </>}
      </PageTabs>
    </>}
  </section>;
}
