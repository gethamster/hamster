import { useId, useState, type FormEvent } from 'react';
import { request } from '@/api';
import { Reauthenticate } from '@/auth/Reauthenticate';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PageTabs } from '@/components/PageTabs';
import { SettingsRow, SettingsStatus } from '@/components/SettingsSection';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { ConfirmInline } from '@/components/ConfirmInline';
import { LoadingPulse } from '@/components/LoadingPulse';
import { toast } from '@/components/ui/sonner';
import { UserRound } from 'lucide-react';
import { Choice, Field, FormSection, formClass } from './AdminControls';
import { useIdentitySettings } from './useIdentitySettings';
import type { PageProps } from './admin-types';

/** Membership remains available even when the optional identity service is unavailable. */
export function PeopleSettings({ data: organization, base: organizationBase, busy: membershipBusy, mutate, orgId, onChanged }: PageProps & { orgId: string; onChanged: () => Promise<void> }) {
  const { session } = useAuth();
  const { base, data, error, refused, notice, busy: identityBusy, reauthenticate, act, refresh, setNotice, alive } = useIdentitySettings(orgId, 'people', onChanged);
  const busy = identityBusy || membershipBusy;
  const [tab, setTab] = useState<'members' | 'invitations' | 'accounts'>('members');
  const [confirmSuspend, setConfirmSuspend] = useState<string | null>(null);
  const [confirmRevoke, setConfirmRevoke] = useState<string | null>(null);
  const [privateLink, setPrivateLink] = useState<{ label: string; url: string } | null>(null);
  const [invitationKind, setInvitationKind] = useState<'existing' | 'new'>('existing');
  const recoveryId = useId();
  const manageIdentity = data?.capabilities?.manageIdentity === true;
  const canInviteNewIdentity = manageIdentity && data?.capabilities?.inviteNewIdentity === true;
  const createNewIdentity = canInviteNewIdentity && invitationKind === 'new';
  function createAccount(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    setPrivateLink(null); void act(async () => {
      await request(`${base}/users`, { method: 'POST', body: JSON.stringify({ name: values.get('name'), email: values.get('email'), password: values.get('password'), recovery: values.get('recovery') === 'on' }) });
      form.reset(); toast.success('Account created. The user can sign in with their initial password.', { id: 'people:account-created' });
    });
  }
  function invite(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);
    setPrivateLink(null); void act(async () => {
      const result = await request<{ signInUrl: string }>(`${base}/invitations`, { method: 'POST', body: JSON.stringify({ name: values.get('name'), subject: createNewIdentity ? undefined : values.get('subject'), email: createNewIdentity ? values.get('email') : undefined }) });
      form.reset(); if (alive.current) { setPrivateLink({ label: 'Invitation link', url: result.signInUrl }); setNotice('Invitation created. Share the link privately with the invited member.'); }
    });
  }
  return <section className="grid w-full min-w-0 gap-6">
    <PanelContentHeader title="People" />
    {error && (tab !== 'members' || data) && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {data?.invitationPolicyError && <p role="alert" className="text-sm text-destructive">{data.invitationPolicyError}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate />}
    {privateLink && <div className={formClass}>
      <Field label={privateLink.label}><Input readOnly value={privateLink.url} onFocus={e => e.currentTarget.select()} autoComplete="off" /></Field>
      <p className="text-sm text-muted-foreground">This link grants account access. Share it only with its intended recipient.</p>
      <Button variant="ghost" className="justify-self-start" onClick={() => setPrivateLink(null)}>Hide link</Button>
    </div>}
    <PageTabs variant="tabs" ariaLabel="People sections" value={tab} onChange={value => { setTab(value); setPrivateLink(null); }} items={[
      { value: 'members', label: 'Members' }, { value: 'invitations', label: 'Invitations' },
      ...(manageIdentity ? [{ value: 'accounts' as const, label: 'Accounts' }] : []),
    ]}>
    {tab === 'members' && <section className="grid gap-3" aria-label="Members">
      {!organization.members.length && <SettingsStatus label="No people in this organization" />}
      <DividedList card>{organization.members.map(person => {
        const identity = data?.users.find(user => user.id === person.id);
        return <DetailRow key={person.id} icon={<UserRound size={16} />} title={person.name}
          meta={<>{person.email && <span>{person.email} · </span>}{person.active ? person.kind === 'guest' ? 'Guest' : 'Member' : 'Suspended'}{identity?.recovery && ' · Recovery account'}{person.id === session.user.id && ' · You'}</>}
          actions={<>
            {manageIdentity && identity?.subject && person.active && <Button variant="secondary" size="sm" disabled={busy} onClick={() => {
              setPrivateLink(null); void act(async () => {
                const result = await request<{ recoveryUrl: string }>(`${base}/users/${encodeURIComponent(person.id)}/recovery`, { method: 'POST', body: '{}' });
                if (alive.current) setPrivateLink({ label: `Recovery link for ${person.name}`, url: result.recoveryUrl });
              }, 'button');
            }}>Issue recovery link</Button>}
            {person.id !== session.user.id && <Button variant="secondary" size="sm" disabled={busy} aria-label={`${person.active ? 'Suspend' : 'Restore'} ${person.name}`} aria-expanded={person.active ? confirmSuspend === person.id : undefined} onClick={() => {
              if (person.active) { setConfirmSuspend(confirmSuspend === person.id ? null : person.id); return; }
              void mutate(`${organizationBase}/members/${person.id}`, { active: true }, 'POST', 'button');
            }}>{person.active ? 'Suspend' : 'Restore'}</Button>}
          </>}
          panel={confirmSuspend === person.id && <ConfirmInline label={`Suspend ${person.name}`} message={`Suspend ${person.name}’s access to this organization?`} confirmLabel="Suspend access" busy={busy}
            onConfirm={async () => { if (await mutate(`${organizationBase}/members/${person.id}`, { active: false }, 'POST', 'button')) setConfirmSuspend(null); }} onCancel={() => setConfirmSuspend(null)} />} />;
      })}</DividedList>
    </section>}
    {tab !== 'members' && !data && !error && <LoadingPulse label="Loading account settings…" />}
    {tab !== 'members' && !data && error && !refused && <Button variant="secondary" className="justify-self-start" onClick={() => void act(refresh)}>Try again</Button>}
      {tab === 'invitations' && data && <>
      <FormSection label="Invite a member" onSubmit={invite} aria-label="Invite a member">
        <fieldset className="grid min-w-0 gap-3" disabled={busy}>
          {canInviteNewIdentity && <Choice label="Identity" value={invitationKind} disabled={busy} onValueChange={value => setInvitationKind(value as 'existing' | 'new')} items={[{ id: 'existing', name: 'Existing identity account' }, { id: 'new', name: 'Create a new identity account' }]} />}
          <Field label="Name"><Input name="name" autoComplete="off" maxLength={200} required /></Field>
          {!createNewIdentity ? <Field label="Identity user ID"><Input name="subject" autoComplete="off" required /></Field> : <Field label="Email"><Input name="email" type="email" autoComplete="off" required /></Field>}
          <Button type="submit" className="justify-self-start">Create</Button>
        </fieldset>
      </FormSection>
      <section className="grid gap-3" aria-labelledby="identity-invitations-heading"><h3 id="identity-invitations-heading" className="text-sm font-medium">Pending invitations</h3>
        {!data.invitations?.length && <SettingsStatus label="No pending invitations" />}
        <DividedList card>{data.invitations?.map(invitation => <DetailRow key={invitation.id} icon={null} title={invitation.subject} meta={invitation.expiresAt && `Expires ${new Date(invitation.expiresAt).toLocaleString()}`}
          actions={<Button variant="secondary" disabled={busy} aria-expanded={confirmRevoke === invitation.id} onClick={() => setConfirmRevoke(confirmRevoke === invitation.id ? null : invitation.id)}>Revoke invitation</Button>}
          panel={confirmRevoke === invitation.id && <ConfirmInline label={`Revoke invitation for ${invitation.subject}`} message={`Revoke the invitation for ${invitation.subject}? You cannot undo this.`} confirmLabel="Revoke" busy={busy}
            onConfirm={() => void act(async () => { await request(`${base}/invitations/${encodeURIComponent(invitation.id)}`, { method: 'DELETE' }); if (alive.current) setConfirmRevoke(null); }, 'button')} onCancel={() => setConfirmRevoke(null)} />} />)}</DividedList>
      </section>
      </>}
      {tab === 'accounts' && data && manageIdentity && <FormSection label={data.mode === 'hosted' ? 'Create a recovery account' : 'Create an account'} onSubmit={createAccount} aria-label="Create identity account">
        <fieldset disabled={busy} className="grid min-w-0 gap-3">
          <Field label="Name"><Input name="name" maxLength={200} autoComplete="off" required /></Field>
          <Field label="Email"><Input name="email" type="email" autoComplete="off" required /></Field>
          <Field label="Initial password"><Input name="password" type="password" autoComplete="new-password" maxLength={1024} required /></Field>
          {data.mode === 'hosted' ? <><input type="hidden" name="recovery" value="on" /><p className="text-sm text-muted-foreground">{canInviteNewIdentity ? 'Invite regular members with a private invitation link from Invitations. This account provides recovery access.' : 'Regular members sign in with single sign-on. This account provides recovery access.'}</p></> : <SettingsRow label="Designated recovery account" htmlFor={recoveryId} control={<input id={recoveryId} type="checkbox" name="recovery" />} />}
          <Button type="submit" className="justify-self-start">Create</Button>
        </fieldset>
      </FormSection>}
    </PageTabs>
  </section>;
}
