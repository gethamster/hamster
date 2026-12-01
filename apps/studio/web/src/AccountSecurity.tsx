import { useEffect, useId, useRef, useState, type FormEvent } from 'react';
import { KeyRound, Shield, ShieldCheck } from 'lucide-react';
import { ApiError, request } from './api';
import { Reauthenticate } from './auth/Reauthenticate';
import { useAuth } from './auth/AuthBoundary';
import { Field, formClass, reloadWarning } from './admin/AdminControls';
import { SettingsNote, SettingsStatus, SettingsActions } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { CopyValue } from './components/CopyValue';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { PageTabs } from './components/PageTabs';
import { SettingsRow } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import { creationOptions, credentialJson, expiry, passwordRequirements, pendingProviderConnectionKey, type PasswordPolicy } from './auth/identity-client';
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';
import { authorizeInPopup } from './authorization-window.mjs';
import { PRODUCT_NAME } from './product-name.mjs';

type Enrollment = { flowId: string; secret: string; expiresAt: number };
type Passkey = { id: string; name: string };
const defaultPasskeyName = `${PRODUCT_NAME} passkey`;
/** Reads a factor's `{ configured }` status, such as the password or the authenticator. */
const loadConfigured = (path: string) => request<{ configured: boolean }>(path).then(value => {
  if (typeof value.configured !== 'boolean') throw new Error('Security settings are unavailable.');
  return value.configured;
});
/** A first load's in-place reason: a refusal's own sentence, otherwise the tab's. */
const loadFailure = (error: unknown, sentence: string) => isAccessRefusal(error) ? userMessage(error, sentence) : sentence;
/** A tab's loading pulse; a load error replaces it as an alert. */
function LoadStatus({ error, children }: { error: string; children: string }) {
  return error ? <p role="alert" className="text-sm text-destructive">{error}</p> : <LoadingPulse label={children} />;
}
export function AccountSecurity() {
  const { session } = useAuth();
  const [tab, setTab] = useState<'password' | 'passkeys' | 'authenticator' | 'accounts'>(() => {
    const params = new URLSearchParams(window.location.search);
    return params.has('identityConnected') || params.has('identityConnectionError') || sessionStorage.getItem(pendingProviderConnectionKey) ? 'accounts' : 'password';
  });
  const [reauthenticate, setReauthenticate] = useState(false);
  const [reauthenticateMessage, setReauthenticateMessage] = useState<string>();
  const [busy, setBusy] = useState(false), [operationError, setOperationError] = useState(() => {
    const value = new URLSearchParams(window.location.search).get('identityConnectionError');
    return { tab: 'accounts', message: value === 'conflict' ? 'This provider is already connected to another account.' : value === 'reauthenticate' ? 'Sign in again before connecting an account.' : value ? 'The account could not be connected. Try again.' : '' };
  });
  const error = operationError.tab === tab ? operationError.message : '';
  const setError = (message: string) => setOperationError({ tab, message });
  const [providers, setProviders] = useState<{id: string; name: string; connected: boolean}[] | null>(null), [providersError, setProvidersError] = useState('');
  const [current, setCurrent] = useState(''), [next, setNext] = useState(''), [passwordError, setPasswordError] = useState('');
  const [policy, setPolicy] = useState<PasswordPolicy | null>(null), [policyError, setPolicyError] = useState('');

  const [passwordRuleError, setPasswordRuleError] = useState('');
  const passwordInput = useRef<HTMLInputElement>(null);

  const [passwordConfigured, setPasswordConfigured] = useState<boolean | null>(null);
  const [totp, setTotp] = useState<Enrollment | null>(null), [code, setCode] = useState(''), [passkeyPending, setPasskeyPending] = useState(false);
  const [passkeyName, setPasskeyName] = useState('');
  const [passkeys, setPasskeys] = useState<Passkey[] | null>(null), [passkeysError, setPasskeysError] = useState('');
  const [totpConfigured, setTotpConfigured] = useState<boolean | null>(null), [totpError, setTotpError] = useState('');
  const alive = useRef(true), operating = useRef(false), passkeyAbort = useRef<AbortController | null>(null);
  const id = useId();
  const [accountId, setAccountId] = useState<string | null>(null), [accountIdError, setAccountIdError] = useState('');
  useEffect(() => {
    alive.current = true;
    const url = new URL(window.location.href), connected = url.searchParams.has('identityConnected');
    if (url.searchParams.has('identityConnected') || url.searchParams.has('identityConnectionError')) {
      url.searchParams.delete('identityConnected'); url.searchParams.delete('identityConnectionError');
      window.history.replaceState(null, '', url);
    }
    void request<{providers: {id: string; name: string; connected: boolean}[]}>('/api/v1/identity/me/providers').then(value => {
      if (!alive.current) return;
      setProviders(value.providers);
      const pending = sessionStorage.getItem(pendingProviderConnectionKey);
      if (pending) {
        sessionStorage.removeItem(pendingProviderConnectionKey);
        const provider = value.providers.find(p => p.id === pending);
        if (provider && !provider.connected) void connectProvider(provider);
      }
    }).catch(e => {
      // The row cannot read connected, so the return's success is said here instead.
      if (connected) toast.success('Account connected.', { id: 'security:connect' });
      if (alive.current) setProvidersError(loadFailure(e, 'Connected accounts are unavailable. Try reopening Security.'));
    });
    void request<{ accountId: string }>('/api/v1/identity/me/account').then(value => { if (typeof value.accountId !== 'string') throw new Error('Account ID missing.'); if (alive.current) setAccountId(value.accountId); }).catch(e => { if (alive.current) setAccountIdError(loadFailure(e, 'Your Account ID is unavailable. Try reopening Security.')); });
    void request<PasswordPolicy>('/api/v1/identity/me/password-policy').then(value => { if (alive.current) setPolicy(value); }).catch(e => { if (alive.current) setPolicyError(loadFailure(e, 'Password requirements are currently unavailable.')); });
    void loadConfigured('/api/v1/identity/me/password').then(value => { if (alive.current) setPasswordConfigured(value); }).catch(e => { if (alive.current) setPasswordError(loadFailure(e, 'Password settings are unavailable. Try reopening Security.')); });
    void refreshPasskeys();
    void loadConfigured('/api/v1/identity/me/totp').then(value => { if (alive.current) setTotpConfigured(value); }).catch(e => { if (alive.current) setTotpError(loadFailure(e, 'Authenticator settings are unavailable. Try reopening Security.')); });
    return () => { alive.current = false; passkeyAbort.current?.abort(); };
  }, []);
  function clearEnrollment() { setTotp(null); setCode(''); }
  /** Loads the passkey list; true when it shows, or when after an add the saved-but-stale warning says so. */
  function refreshPasskeys(afterAction = false) {
    return request<{ passkeys: Passkey[] }>('/api/v1/identity/me/passkeys').then(value => {
      if (alive.current) { setPasskeys(value.passkeys); setPasskeysError(''); }
      return true;
    }, e => {
      if (!alive.current) return false;
      const sentence = 'Passkeys are unavailable. Try reopening Security.';
      const outcome = failedReadOutcome(e, { shown: passkeys !== null, started: afterAction });
      if (outcome === 'toast') { reloadWarning('passkeys', 'security:reload', e); return true; }
      setPasskeys(null); setPasskeysError(outcome === 'refused' ? userMessage(e, sentence) : sentence);
      return false;
    });
  }
  useEffect(() => {
    if (!totp) return;
    const timer = window.setTimeout(() => { clearEnrollment(); setError('Authenticator setup expired. Start setup again.'); }, Math.max(0, totp.expiresAt - Date.now()));
    return () => window.clearTimeout(timer);
  }, [totp]);
  /** Runs one change at a time. Each operation keeps its failure in the section where it started. */
  async function act(work: () => Promise<void>, toastId?: string) {
    if (operating.current) return;
    operating.current = true; setBusy(true); setError('');
    try {
      await runAction(work, { toastId, onFormError: message => { if (alive.current) setError(message); }, describe: e => {
        const reauthenticate = e instanceof ApiError && e.code === 'reauthentication_required';
        const expired = e instanceof ApiError && (e.code === 'flow_expired' || e.code === 'login_expired');
        if (alive.current) { if (reauthenticate) setReauthenticate(true); if (expired) clearEnrollment(); }
        // A reauthentication refusal of a button is shown by <Reauthenticate> in place, so it does not toast as well.
        if (toastId && reauthenticate) return null;
        return expired ? 'Security verification expired. Start setup again.' : e instanceof DOMException && (e.name === 'NotAllowedError' || e.name === 'AbortError') ? 'Passkey registration was cancelled or timed out. Start again when you are ready.' : userMessage(e, 'Your security settings couldn’t be updated. Try again.');
      } });
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  async function connectProvider(provider: {id: string; name: string}) {
    const flow = authorizeInPopup(
      request<{redirectUrl: string}>(`/api/v1/identity/me/providers/${encodeURIComponent(provider.id)}`, { method: 'POST', body: '{}' }).then(result => result.redirectUrl),
      () => { void request<{providers: {id: string; name: string; connected: boolean}[]}>('/api/v1/identity/me/providers').then(value => { if (alive.current) setProviders(value.providers); }); },
    );
    await act(async () => {
      try {
        await flow;
      } catch (e) {
        if (e instanceof ApiError && e.code === 'reauthentication_required') {
          sessionStorage.setItem(pendingProviderConnectionKey, provider.id);
          setReauthenticateMessage(`Sign in again to finish connecting ${provider.name}. The connection will resume automatically.`);
        }
        throw e;
      }
    }, 'security:connect');
  }
  async function addPasskey() {
    await act(async () => {
      if (!window.PublicKeyCredential || !navigator.credentials) throw new Error('Passkeys are unavailable in this browser. Use another browser, or choose a different sign-in method.');
      const value = await request('/api/v1/identity/me/passkeys', { method: 'POST', body: '{}' });
      if (!alive.current) return;
      const expiresAt = expiry(value.expiresIn);
      if (!value.flowId || !value.passkeyId) throw new Error('Passkey registration could not start. Try again.');
      const options = typeof value.publicKeyCredentialCreationOptions === 'string' ? JSON.parse(value.publicKeyCredentialCreationOptions) : value.publicKeyCredentialCreationOptions;
      const controller = new AbortController(); passkeyAbort.current = controller; setPasskeyPending(true);
      const credential = await navigator.credentials.create({ publicKey: creationOptions(options), signal: controller.signal }) as PublicKeyCredential | null;
      if (!credential) throw new Error('Passkey registration cancelled.');
      if (!alive.current) return;
      if (Date.now() >= expiresAt) throw new Error('Passkey registration expired. Start registration again.');
      await request(`/api/v1/identity/me/passkeys/${encodeURIComponent(value.passkeyId)}`, { method: 'POST', body: JSON.stringify({ flowId: value.flowId, publicKeyCredential: credentialJson(credential), passkeyName: passkeyName.trim() || defaultPasskeyName }) });
      if (alive.current) setPasskeyName('');
      // The refreshed list or the saved-but-stale warning confirms the new passkey; the toast is only for when neither shows.
      if (!alive.current || !await refreshPasskeys(true)) toast.success('Passkey registered.', { id: 'security:passkey' });
    });
    passkeyAbort.current = null; if (alive.current) setPasskeyPending(false);
  }
  function changePassword(event: FormEvent) {
    event.preventDefault(); if (operating.current) return;
    operating.current = true; setBusy(true);
    setPasswordError(''); setPasswordRuleError('');

    void request('/api/v1/identity/me/password', { method: 'POST', body: JSON.stringify({ ...(passwordConfigured ? { currentPassword: current } : {}), newPassword: next }) })
      .then(() => { if (alive.current) { setCurrent(''); setNext(''); setPasswordConfigured(true); } toast.success('Password saved.', { id: 'security:password' }); })
      .catch(e => {
        if (!alive.current) return;

        if (e instanceof ApiError && e.code === 'password_policy') {
          setPasswordRuleError(e.message);

          requestAnimationFrame(() => {
            if (!alive.current) return;
            passwordInput.current?.focus();
            passwordInput.current?.select();
          });
          return;
        }
        setPasswordError(userMessage(e, 'Your password could not be updated. Try again.'));
        if (e instanceof ApiError && e.code === 'reauthentication_required') setReauthenticate(true);
      })
      .finally(() => { operating.current = false; if (alive.current) setBusy(false); });
  }
  const policyText = policy ? passwordRequirements(policy) : policyError || 'Loading password requirements…';
  return <section className="grid w-full min-w-0 gap-6">
    <PageTabs renderHeader={tabs => <PanelContentHeader title="Security" tabs={tabs} />}
      toolbar={reauthenticate ? <Reauthenticate message={reauthenticateMessage} /> : undefined}
      variant="tabs" ariaLabel="Security sections" value={tab} onChange={setTab} items={[
      { value: 'password', label: 'Password' }, { value: 'passkeys', label: 'Passkeys' },
      { value: 'authenticator', label: 'Authenticator' }, { value: 'accounts', label: 'Connected accounts' },
    ]}>
    {tab === 'accounts' && error && <p id={`${id}-operation-error`} role="alert" className="text-sm text-destructive">{error}</p>}
    {tab === 'accounts' && providers === null && <LoadStatus error={providersError}>Loading connected accounts…</LoadStatus>}
    {tab === 'accounts' && providers?.length === 0 && <SettingsStatus label="No sign-in providers configured." />}
    {tab === 'accounts' && providers && providers.length > 0 && <DividedList as="div" card aria-label="Connected accounts">
      {providers.map(provider => <SettingsRow key={provider.id} label={provider.name} control={provider.connected ? <span className="text-sm text-muted-foreground">Connected</span> : <Button variant="secondary" size="sm" aria-label={`Connect ${provider.name}`} disabled={busy} onClick={() => void connectProvider(provider)}>Connect</Button>} />)}
    </DividedList>}
    {tab === 'accounts' && (accountId !== null ? <DividedList as="div" card aria-label="Account ID"><SettingsRow label="Account ID" control={<CopyValue value={accountId} label="Account ID" toastId="security:copy-account-id" />} /></DividedList> : accountIdError && <p role="alert" className="text-sm text-destructive">{accountIdError}</p>)}
    {tab === 'passkeys' && passkeys === null && <LoadStatus error={passkeysError}>Loading passkeys…</LoadStatus>}
    {tab === 'passkeys' && passkeys?.length === 0 && <SettingsStatus label="No passkeys." />}
    {tab === 'passkeys' && passkeys && <DividedList card aria-label="Passkeys">{passkeys.map(passkey => <DetailRow key={passkey.id} icon={<KeyRound size={16} aria-hidden="true" />} title={passkey.name || defaultPasskeyName} />)}</DividedList>}
    {tab === 'passkeys' && <form className={formClass} aria-label="Add a passkey" aria-describedby={error ? `${id}-operation-error` : undefined} onSubmit={event => { event.preventDefault(); void addPasskey(); }}>
      <Field label="Name"><Input placeholder={defaultPasskeyName} value={passkeyName} onChange={e => setPasskeyName(e.target.value)} maxLength={100} disabled={busy} /></Field>
      {error && <p id={`${id}-operation-error`} role="alert" className="text-sm text-destructive">{error}</p>}
      {passkeyPending && <p role="status" className="text-sm">Complete the passkey prompt in your browser. Registration expires after five minutes.</p>}
      <SettingsActions>
        {passkeyPending && <Button size="sm" type="button" variant="ghost" onClick={() => passkeyAbort.current?.abort()}>Cancel passkey registration</Button>}
        <Button size="sm" type="submit" disabled={busy || passkeys === null}>{passkeyPending ? 'Registering…' : 'Add a passkey'}</Button>
      </SettingsActions>
    </form>}
    {tab === 'passkeys' && !!passkeys?.length && <SettingsNote>To remove a passkey, contact your administrator.</SettingsNote>}
    {tab === 'authenticator' && <section className="grid gap-3" aria-label="Authenticator">
      {error && <p id={`${id}-operation-error`} role="alert" className="text-sm text-destructive">{error}</p>}
      {totpConfigured === null && <LoadStatus error={totpError}>Loading authenticator settings…</LoadStatus>}
      {totpConfigured !== null && <DividedList card><DetailRow icon={totpConfigured ? <ShieldCheck size={16} aria-hidden="true" /> : <Shield size={16} aria-hidden="true" />} title="Authenticator" meta={totpConfigured ? 'Registered' : 'Not enabled'}
        actions={!totpConfigured && !totp && <Button size="sm" variant="secondary" disabled={busy} onClick={() => void act(async () => {
          const value = await request('/api/v1/identity/me/totp', { method: 'POST', body: '{}' });
          if (!value.flowId || !value.secret) throw new Error('Authenticator setup could not start. Try again.');
          if (alive.current) setTotp({ flowId: value.flowId, secret: value.secret, expiresAt: expiry(value.expiresIn) });
        }, 'security:totp-setup')}>Set up</Button>} /></DividedList>}
      {totp && <form className={formClass} aria-label="Set up authenticator" aria-describedby={error ? `${id}-operation-error` : undefined} onSubmit={e => {
        e.preventDefault(); void act(async () => {
          if (Date.now() >= totp.expiresAt) { clearEnrollment(); throw new Error('Authenticator setup expired. Start setup again.'); }
          try { await request('/api/v1/identity/me/totp/verify', { method: 'POST', body: JSON.stringify({ code, flowId: totp.flowId }) }); }
          finally { if (alive.current) clearEnrollment(); }
          if (alive.current) { clearEnrollment(); setTotpConfigured(true); }
        });
      }}>
        <p className="text-sm">Add this secret to your authenticator, then enter its code. Setup expires after five minutes.</p>
        <fieldset className="grid min-w-0 gap-3" disabled={busy}>
          <Field label="Setup secret"><Input readOnly value={totp.secret} autoComplete="off" /></Field>
          <Field label="Verification code"><Input inputMode="numeric" autoComplete="one-time-code" pattern="[0-9]{6}" maxLength={6} value={code} aria-invalid={Boolean(error) || undefined} aria-describedby={error ? `${id}-operation-error` : undefined} onChange={e => { setCode(e.target.value); setError(''); }} required /></Field>
          <SettingsActions busy={busy} submitLabel="Verify" busyLabel="Verifying…" onCancel={clearEnrollment} />
        </fieldset>
      </form>}
    </section>}
    {tab === 'authenticator' && totpConfigured && <SettingsNote>To remove an authenticator, contact your administrator.</SettingsNote>}
    {tab === 'password' && passwordConfigured === null && <LoadStatus error={passwordError}>Loading password settings…</LoadStatus>}
    {tab === 'password' && passwordConfigured !== null && <form className={formClass} aria-label={passwordConfigured ? 'Change password' : 'Add password'} onSubmit={changePassword}>
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        {/* Password managers tie the new password to the account through this username field. */}
        {session.user.email && <input type="text" name="username" autoComplete="username" value={session.user.email} readOnly hidden />}
        {passwordConfigured && <Field label="Current password"><Input type="password" autoComplete="current-password" value={current} onChange={e => { setCurrent(e.target.value); setPasswordError(''); }} maxLength={1024} aria-invalid={Boolean(passwordError)} aria-describedby={passwordError ? `${id}-password-error` : undefined} required /></Field>}
        <Field label={passwordConfigured ? 'New password' : 'Password'}>
          <Input type="password" autoComplete="new-password" value={next} ref={passwordInput}
            maxLength={1024}
            onChange={event => {
              setNext(event.target.value);
              setPasswordRuleError('');
              setPasswordError('');
            }}
            aria-invalid={Boolean(passwordError || passwordRuleError)}
            aria-describedby={`${id}-password-policy${passwordError ? ` ${id}-password-error` : ''}`}
            required />
        </Field>
        <p id={`${id}-password-policy`} role={passwordRuleError ? 'alert' : undefined}
          className={`text-sm ${passwordRuleError ? 'text-destructive' : 'text-muted-foreground'}`}>
          {passwordRuleError || policyText}
          {passwordRuleError && <span className="mt-2 block text-muted-foreground">{policyText}</span>}
        </p>
        {passwordError && <p id={`${id}-password-error`} role="alert" className="text-sm text-destructive">{passwordError}</p>}
        <SettingsActions busy={busy} submitLabel={passwordConfigured ? 'Update' : 'Add'} />
      </fieldset>
    </form>}
    </PageTabs>
  </section>;
}
