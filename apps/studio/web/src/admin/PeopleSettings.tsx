import { useId, useRef, useState, type Dispatch, type FormEvent, type ReactNode, type SetStateAction } from 'react';
import { Checkbox } from '@/components/ui/checkbox';
import { ApiError, request } from '@/api';
import { Reauthenticate } from '@/auth/Reauthenticate';
import { passwordRequirements, type PasswordPolicy } from '@/auth/identity-client';
import { userMessage } from '@/api-errors.mjs';
import { useAuth } from '@/auth/AuthBoundary';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PageTabs } from '@/components/PageTabs';
import { SettingsActions, SettingsRow, SettingsSection, SettingsStatus } from '@/components/SettingsSection';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { ConfirmInline } from '@/components/ConfirmInline';
import { LoadingPulse } from '@/components/LoadingPulse';
import { UserRound } from 'lucide-react';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Field, FormSection } from './AdminControls';
import { useIdentitySettings } from './useIdentitySettings';
import { revokeMemberGitConnections } from '@/git-connections';
import { MemberRole, roleDetails, roleSummary } from './MemberRole';
import type { PageProps } from './admin-types';
import { PRODUCT_NAME } from '@/product-name.mjs';
import { InvitationAccessEditor, InviteAccessFields, MAX_INVITE_EMAILS, ArchivedProjectsReason, accessSummary, invitableProjects, parseEmails, type InviteTerms } from './InviteAccess';
import { dateAndTime } from '../reader-dates.mjs';

/** How regular members get in, beside the hosted recovery-account form. Where the instance's identity service can
 * send mail it emails new invitations, so there is nothing to add. */
function regularMembersLine(canInviteNewIdentity: boolean, emailInvitations: boolean): string | null {
  if (!canInviteNewIdentity) return 'Regular members sign in with single sign-on.';
  if (emailInvitations) return null;
  return 'Invite regular members with a private invitation link from Invitations.';
}

/** A link the People page shows once: `note` replaces the panel's general warning, and `notice`
 * is the sentence above it. An invitation's link (`invitationId`) shows only while this view
 * lists that invitation as pending. */
export type PrivateLink = {
  label: string; url: string; note?: string; notice?: string; invitationId?: string; memberId?: string;
};

/** The notice for an emailed invitation to an address that already has an account: the email
 * carries a join link, and that account joins when it signs in from the link. */
function existingAccountNotice(name: string): string {
  return `Invitation sent. ${name || 'This teammate'} already has an account; they join when they open the email and sign in.`;
}

/** What the administrator does with a join link: the instance sent no email. */
function joinLinkNote(name: string): string {
  return `Send this link to ${name || 'this teammate'} privately. It works once, for their account only, for 7 days.`;
}

type Invited =
  | { sent: false; existingAccount: true; joinUrl: string; invitationId: string }
  | { signInUrl: string; invitationId: string };

/** Membership remains available even when the optional identity service is unavailable. */
export function PeopleSettings({
  data: organization, base: organizationBase, busy: membershipBusy, mutate, orgId, onChanged,
  linkPanel, privateLink, setPrivateLink,
}: PageProps & {
  orgId: string; onChanged: () => Promise<boolean>; linkPanel: ReactNode; privateLink: PrivateLink | null;
  setPrivateLink: Dispatch<SetStateAction<PrivateLink | null>>;
}) {
  const { session } = useAuth();
  const { base, data, error, refused, notice, busy: identityBusy, reauthenticate, act, retry, setNotice, alive } = useIdentitySettings(orgId, onChanged);
  const busy = identityBusy || membershipBusy;
  const [tab, setTab] = useState<'members' | 'invitations' | 'accounts'>('members');
  const [confirmSuspend, setConfirmSuspend] = useState<string | null>(null);
  const [confirmRevoke, setConfirmRevoke] = useState<string | null>(null);
  const [editingInvitation, setEditingInvitation] = useState<string | null>(null);
  const [terms, setTerms] = useState<InviteTerms>({ projects: [], role: 'Contributor', note: '' });
  const inviteProjects = organization.projects.map(project => ({ id: project.id, name: project.name, archived: project.archived }));
  const listedProjects = invitableProjects(inviteProjects, terms.projects);
  const archivedTicked = listedProjects.some(project => project.archived);
  const [changingRole, setChangingRole] = useState<string | null>(null);
  const [confirmGit, setConfirmGit] = useState<string | null>(null);
  const tiers = organization.tiers ?? [];
  const recoveryId = useId();
  const [accountError, setAccountError] = useState('');
  const [invitationError, setInvitationError] = useState('');
  const accountErrorId = useId();
  const invitationErrorId = useId();
  const archivedReasonId = useId();

  const [passwordError, setPasswordError] = useState('');
  const passwordInput = useRef<HTMLInputElement>(null);
  const passwordErrorId = `${recoveryId}-password-error`;

  const [passwordPolicy, setPasswordPolicy] = useState<PasswordPolicy | null>(null);
  const [policyError, setPolicyError] = useState('');
  const passwordPolicyId = `${recoveryId}-password-policy`;

  const [emailError, setEmailError] = useState('');
  const emailInput = useRef<HTMLTextAreaElement>(null);
  const emailErrorId = `${recoveryId}-email-error`;

  const manageIdentity = data?.capabilities?.manageIdentity === true;
  const canInviteNewIdentity = manageIdentity && data?.capabilities?.inviteNewIdentity === true;
  const emailInvitations = data?.capabilities?.emailInvitations === true;
  const canInvite = manageIdentity || data?.capabilities?.inviteMembers === true;
  const membersLine = regularMembersLine(canInviteNewIdentity, emailInvitations);
  // A link ends with its invitation only after a loaded list showed that invitation pending and a
  // later one omits it; a reload that failed or was refused says nothing, so the once-shown link stays.
  const linkInvitation = privateLink?.invitationId;
  const linkPending = data?.invitations.some(invitation => invitation.id === linkInvitation) === true;
  const [linkListed, setLinkListed] = useState<string | undefined>();
  if (linkPending && linkListed !== linkInvitation) setLinkListed(linkInvitation);
  const linkShown = !linkInvitation || !data || linkPending || linkListed !== linkInvitation;

  async function changeTab(value: typeof tab) {
    setTab(value); setPrivateLink(null); setAccountError(''); setInvitationError('');
    if (value !== 'accounts' || passwordPolicy) return;

    setPolicyError('');
    try {
      const policy = await request<PasswordPolicy>('/api/v1/identity/me/password-policy');
      if (alive.current) setPasswordPolicy(policy);
    } catch (error) {
      if (alive.current) {
        setPolicyError(userMessage(error, 'Password requirements are currently unavailable.'));
      }
    }
  }

  function createAccount(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);

    setPasswordError(''); setAccountError('');
    setPrivateLink(null); void act(async () => {
      await request(`${base}/users`, { method: 'POST', body: JSON.stringify({ name: values.get('name'), email: values.get('email'), password: values.get('password'), recovery: values.get('recovery') === 'on' }) });

      form.reset(); return 'Account created. The user can sign in with their initial password.';
    }, { onFormError: setAccountError, onError: error => {
      if (!(error instanceof ApiError) || error.code !== 'password_policy') return false;

      if (!alive.current) return true;
      setPasswordError(error.message);

      requestAnimationFrame(() => {
        if (!alive.current) return;
        passwordInput.current?.focus();
        passwordInput.current?.select();
      });
      return true;
    } });
  }
  function invite(event: FormEvent<HTMLFormElement>) {
    event.preventDefault(); const form = event.currentTarget; const values = new FormData(form);

    setEmailError(''); setInvitationError('');
    const emails = parseEmails(String(values.get('email') ?? ''));
    if (!emails.length || emails.length > MAX_INVITE_EMAILS) {
      setEmailError(emails.length ? `Invite at most ${MAX_INVITE_EMAILS} people at once.` : 'Enter an email address.');
      return;
    }
    const body = (email: string, name?: string) => JSON.stringify({ email, name, projects: terms.projects, role: terms.role, note: terms.note });
    if (emails.length > 1) {
      setPrivateLink(null); void act(async () => {
        const failed: string[] = [];
        let sent = 0;
        for (const email of emails) {
          try {
            const result = await request<Invited>(`${base}/invitations`, { method: 'POST', body: body(email) });
            if ('sent' in result && result.sent) sent += 1; else failed.push(`${email}: this instance sends no email, so invite it alone for its link`);
          } catch (failure) {
            failed.push(`${email}: ${userMessage(failure)}`);
          }
        }
        if (!failed.length) { form.reset(); setTerms({ projects: [], role: 'Contributor', note: '' }); }
        if (!failed.length) return `Invited ${sent} people.`;
        if (alive.current) setNotice(`Invited ${sent} of ${emails.length}. Not invited: ${failed.join('; ')}`);
      }, { onFormError: setInvitationError });
      return;
    }
    const [email] = emails;
    setPrivateLink(null); void act(async () => {
      const name = String(values.get('name') ?? '').trim();
      const result = await request<Invited>(`${base}/invitations`, {
        method: 'POST', body: body(email, String(values.get('name') ?? '')),
      });
      form.reset(); setTerms({ projects: [], role: 'Contributor', note: '' });
      if ('sent' in result && result.sent) {
        if (alive.current) setNotice(result.existingAccount ? existingAccountNotice(name) : 'Invitation sent.');
        return;
      }
      if ('joinUrl' in result) {
        const notice = `Invitation created. ${name || 'This teammate'} already has an account. This instance sends no email.`;
        setPrivateLink({
          label: 'Join link', url: result.joinUrl, note: joinLinkNote(name), notice,
          invitationId: result.invitationId,
        });
        return;
      }
      if (!('signInUrl' in result)) throw new Error(`${PRODUCT_NAME} returned no invitation link. Refresh the page.`);
      const notice = 'Invitation created.';
      setPrivateLink({
        label: 'Invitation link', url: result.signInUrl, notice, invitationId: result.invitationId,
      });
    }, { onFormError: setInvitationError, onError: error => {
      if (!(error instanceof ApiError) || error.code !== 'existingAccount') return false;

      if (!alive.current) return true;
      setEmailError(error.message);
      requestAnimationFrame(() => {
        if (!alive.current) return;
        emailInput.current?.focus();
        emailInput.current?.select();
      });
      return true;
    } });
  }
  return <section className="grid w-full min-w-0 gap-5">
    <PageTabs renderHeader={tabs => <PanelContentHeader title="People" tabs={tabs} />}
      toolbar={(error || data?.invitationPolicyError || notice || reauthenticate) ? <>
    {error && (tab !== 'members' || data) && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {data?.invitationPolicyError && <p role="alert" className="text-sm text-destructive">{data.invitationPolicyError}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate />}
      </> : undefined} variant="tabs" ariaLabel="People sections" value={tab}
      onChange={value => void changeTab(value)} items={[
      { value: 'members', label: 'Members' }, { value: 'invitations', label: 'Invitations' },
      ...(manageIdentity ? [{ value: 'accounts' as const, label: 'Accounts' }] : []),
    ]}>
    {tab === 'members' && <section className="grid gap-3" aria-label="Members">
      {!organization.members.length && <SettingsStatus label="No people in this organization" />}
      {organization.memberCount != null && organization.memberCount > organization.members.length && <p className="text-sm text-muted-foreground">Showing {organization.members.length.toLocaleString()} of {organization.memberCount.toLocaleString()} members</p>}
      <DividedList card>{organization.members.map(person => {
        const identity = data?.users.find(user => user.id === person.id);
        const hasRole = person.kind !== 'guest' && !!person.access;
        const details = hasRole ? roleDetails(person, tiers) : [];
        const canChangeRole = hasRole && person.active && tiers.length > 0;
        const otherMember = person.id !== session.user.id;
        return <DetailRow key={person.id} icon={<UserRound size={16} />} title={person.name}
          meta={<>{person.email && <span>{person.email} · </span>}{person.active ? person.kind === 'guest' ? 'Guest' : roleSummary(person, tiers) : 'Suspended'}{identity?.recovery && ' · Recovery account'}{person.id === session.user.id && ' · You'}</>}
          children={details.length > 0 && <p className="text-sm text-muted-foreground">{details.join(' · ')}</p>}
          actions={<>
            {(canChangeRole || otherMember) && <DropdownMenu modal={false}>
              <DropdownMenuTrigger render={<Button variant="secondary" size="sm" disabled={busy} />} aria-label={`Manage ${person.name}`}>
                Manage
              </DropdownMenuTrigger>
              <DropdownMenuContent aria-label={`Actions for ${person.name}`} side="bottom" align="end">
                {canChangeRole && <DropdownMenuItem disabled={busy} onClick={() => { setChangingRole(person.id); setConfirmSuspend(null); setConfirmGit(null); }}>Change role</DropdownMenuItem>}
                {otherMember && <>
                {manageIdentity && identity?.subject && person.active && <DropdownMenuItem disabled={busy} onClick={() => {
                  setPrivateLink(null); void act(async () => {
                    const result = await request<{ recoveryUrl: string }>(`${base}/users/${encodeURIComponent(person.id)}/recovery`, { method: 'POST', body: '{}' });
                    setPrivateLink({ label: `Recovery link for ${person.name}`, url: result.recoveryUrl, memberId: person.id });
                  }, { toastId: 'identity:recovery-link' });
                }}>Issue recovery link</DropdownMenuItem>}
                <DropdownMenuItem disabled={busy} aria-label={`Revoke Git access tokens for ${person.name}`} onClick={() => { setConfirmGit(person.id); setConfirmSuspend(null); setChangingRole(null); }}>Revoke Git access tokens</DropdownMenuItem>
                <DropdownMenuItem disabled={busy} aria-label={`${person.active ? 'Suspend' : 'Restore'} ${person.name}`} onClick={() => {
                  if (person.active) { setConfirmSuspend(person.id); setChangingRole(null); setConfirmGit(null); return; }
                  void mutate(`${organizationBase}/members/${person.id}`, { active: true }, { toastId: 'admin:restore-member' });
                }}>{person.active ? 'Suspend' : 'Restore'}</DropdownMenuItem>
                </>}
              </DropdownMenuContent>
            </DropdownMenu>}
          </>}
          panel={confirmGit === person.id ? <ConfirmInline label={`Revoke Git access tokens for ${person.name}`} message={`Revoke all Git access tokens for ${person.name}? Git stops accepting them at once. They can create new tokens while they have access.`} confirmLabel="Revoke Git access tokens" busy={busy}
            onConfirm={() => void act(async () => {
              const { revoked } = await revokeMemberGitConnections(person.id);
              setConfirmGit(null);
              return revoked === 1 ? `Revoked 1 Git access token for ${person.name}.` : `Revoked ${revoked} Git access tokens for ${person.name}.`;
            }, { toastId: 'admin:revoke-git' })} onCancel={() => setConfirmGit(null)} />
            : changingRole === person.id ? <MemberRole person={person} tiers={tiers} projects={organization.projects} orgId={orgId} base={organizationBase} busy={busy} mutate={mutate} onDone={() => setChangingRole(null)} />
            : confirmSuspend === person.id && <ConfirmInline label={`Suspend ${person.name}`} message={`Suspend ${person.name}’s access to this organization?`} confirmLabel="Suspend access" busy={busy}
            onConfirm={async () => { if (await mutate(`${organizationBase}/members/${person.id}`, { active: false }, { toastId: 'admin:suspend-member' })) setConfirmSuspend(null); }} onCancel={() => setConfirmSuspend(null)} /> || (privateLink?.memberId === person.id && linkPanel)} />;
      })}</DividedList>
    </section>}
    {tab !== 'members' && !data && !error && <LoadingPulse label="Loading account settings…" />}
    {tab !== 'members' && !data && error && !refused && <Button variant="secondary" className="justify-self-start" onClick={retry}>Try again</Button>}
      {tab === 'invitations' && data && <>
      {!canInvite && <p className="text-sm text-muted-foreground">Only a workspace administrator can invite people.</p>}
      {canInvite && <FormSection label="Invite a member" onSubmit={invite} aria-describedby={invitationError ? invitationErrorId : undefined}>
        <fieldset className="grid min-w-0 gap-3" disabled={busy}>
          <Field label="Email">
            <Textarea ref={emailInput} name="email" autoComplete="off" rows={2}
              placeholder="ana@example.com, li@example.com"
              aria-invalid={!!emailError || undefined}
              aria-describedby={emailError ? emailErrorId : undefined}
              onChange={() => setEmailError('')} required />
          </Field>
          <p id={emailErrorId} role="alert" hidden={!emailError} className="text-sm text-destructive">{emailError}</p>
          <p className="m-0 px-(--card-inset) text-sm text-muted-foreground">Paste one address or many. A name applies when you invite one person.</p>
          <Field label="Name (optional)"><Input name="name" autoComplete="off" maxLength={200} /></Field>
          <InviteAccessFields value={terms} onChange={setTerms} projects={listedProjects} projectsReason={archivedTicked && <ArchivedProjectsReason id={archivedReasonId} />} disabled={busy} />
          {invitationError && <p id={invitationErrorId} role="alert" className="text-sm text-destructive">{invitationError}</p>}
          <SettingsActions busy={busy} disabled={archivedTicked} submitLabel="Create" submitDescribedBy={archivedTicked ? archivedReasonId : undefined} />
        </fieldset>
      </FormSection>}
      {linkShown && linkPanel}
      <SettingsSection label="Pending invitations">
        {!data.invitations?.length && <SettingsStatus label="No pending invitations" />}
        <DividedList card>{data.invitations?.map(invitation => { const person = invitation.name ?? invitation.subject; return <DetailRow key={invitation.id} icon={null} title={person}
          meta={<>{invitation.email && <span>{invitation.email} · </span>}{invitation.existingAccount && 'Existing account · '}{invitation.expiresAt && `Expires ${dateAndTime(invitation.expiresAt)}`}</>}
          children={<p className="text-sm text-muted-foreground">{accessSummary(invitation.access)}{invitation.note && ' · With a note'}</p>}
          actions={<>
            <Button variant="secondary" size="sm" disabled={busy} aria-label={`Edit access for ${person}`} aria-expanded={editingInvitation === invitation.id} onClick={() => { setEditingInvitation(editingInvitation === invitation.id ? null : invitation.id); setConfirmRevoke(null); }}>Edit access</Button>
            <Button variant="secondary" size="sm" disabled={busy} aria-label={`Revoke invitation for ${person}`} aria-expanded={confirmRevoke === invitation.id} onClick={() => { setConfirmRevoke(confirmRevoke === invitation.id ? null : invitation.id); setEditingInvitation(null); }}>Revoke</Button>
          </>}
          panel={editingInvitation === invitation.id ? <InvitationAccessEditor label={`Edit access for ${person}`} access={invitation.access} note={invitation.note} projects={inviteProjects} busy={busy}
            onCancel={() => setEditingInvitation(null)}
            onSave={edited => void act(async () => {
              await request(`${base}/invitations/${encodeURIComponent(invitation.id)}`, { method: 'PATCH', body: JSON.stringify(edited) });
              if (alive.current) setEditingInvitation(null);
              return `Access updated for ${person}.`;
            }, { toastId: 'identity:edit-invitation' })} />
          : confirmRevoke === invitation.id && <ConfirmInline label={`Revoke invitation for ${person}`} message={`Revoke the invitation for ${person}? You cannot undo this.`} confirmLabel="Revoke" busy={busy}
            onConfirm={() => void act(async () => {
              await request(`${base}/invitations/${encodeURIComponent(invitation.id)}`, { method: 'DELETE' });
              setPrivateLink(link => link?.invitationId === invitation.id ? null : link);
              if (alive.current) setConfirmRevoke(null);
            }, { toastId: 'identity:revoke-invitation' })} onCancel={() => setConfirmRevoke(null)} />} />; })}</DividedList>
      </SettingsSection>
      </>}
      {tab === 'accounts' && data && manageIdentity && <FormSection label={data.mode === 'hosted' ? 'Create a recovery account' : 'Create an account'} onSubmit={createAccount} aria-describedby={accountError ? accountErrorId : undefined}>
        <fieldset disabled={busy} className="grid min-w-0 gap-3">
          <Field label="Name"><Input name="name" maxLength={200} autoComplete="off" required /></Field>
          <Field label="Email"><Input name="email" type="email" autoComplete="off" required /></Field>
          <Field label="Initial password">
            <Input ref={passwordInput} name="password" type="password" autoComplete="new-password"
              maxLength={1024} aria-invalid={!!passwordError || undefined}
              aria-describedby={`${passwordPolicyId}${passwordError ? ` ${passwordErrorId}` : ''}`}
              onChange={() => setPasswordError('')} required />
          </Field>
          {passwordError && <p id={passwordErrorId} role="alert" className="text-sm text-destructive">
            {passwordError}
          </p>}
          <p id={passwordPolicyId} role={policyError ? 'alert' : undefined}
            className={policyError ? 'text-sm text-destructive' : 'text-sm text-muted-foreground'}>
            {passwordPolicy ? passwordRequirements(passwordPolicy)
              : policyError || 'Loading password requirements…'}
          </p>
          {data.mode === 'hosted' ? <><input type="hidden" name="recovery" value="on" />{membersLine && <p className="text-sm text-muted-foreground">{membersLine}</p>}</> : <SettingsRow label="Designated recovery account" htmlFor={recoveryId} control={<Checkbox id={recoveryId} name="recovery" value="on" />} />}
          {accountError && <p id={accountErrorId} role="alert" className="text-sm text-destructive">{accountError}</p>}
          <SettingsActions busy={busy} submitLabel="Create" />
        </fieldset>
      </FormSection>}
    </PageTabs>
  </section>;
}
