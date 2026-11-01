import { useEffect, useId, useRef, useState, type FormEvent } from 'react';
import { HamsterLogo } from '../components/HamsterLogo';
import { Button } from '../components/ui/button';
import { Input } from '../components/ui/input';
import { Field } from '../admin/AdminControls';
import { assertionOptions, bindingExpired, credentialJson, decode, discoverPasskey, expiry, loadConfiguration, loadPasswordPolicy, passwordRequirements, send, type LoginConfig, type PasswordPolicy } from './identity-client';

type Recovery = { subject: string; code: string; emailCode?: string };
type Flow = { id: string; token: string; enrollment: boolean; expiresAt: number; secret?: string };
function recoveryLink(): Recovery | null {
  try {
    const hash = new URLSearchParams(window.location.hash.slice(1));
    const invite = hash.get('invite');
    if (invite) {
      const value = JSON.parse(new TextDecoder().decode(decode(invite)));
      if (typeof value.subject === 'string' && typeof value.code === 'string') return value;
    }
    const reset = hash.get('reset');
    if (reset && reset.indexOf(':') > 0) { const at = reset.indexOf(':'); return { subject: reset.slice(0, at), code: reset.slice(at + 1) }; }
  } catch { /* Invalid recovery links are handled without exposing their contents. */ }
  return null;
}
function callbackFlow(): Flow | null {
  const params = new URLSearchParams(window.location.search);
  const id = params.get('mfa');
  return id ? { id, token: '', enrollment: params.get('enroll') === '1', expiresAt: expiry() } : null;
}
export function Login({ onAuthenticated, sessionError = '' }: { onAuthenticated: () => Promise<void>; sessionError?: string }) {
  const [config, setConfig] = useState<LoginConfig | null>(null);
  const [loading, setLoading] = useState(true), [busy, setBusy] = useState(false), [error, setError] = useState(() => {
    const code = new URLSearchParams(window.location.search).get('identityError');
    return code === 'existingAccount' ? 'An account with this email already exists. Sign in, then connect the provider in Settings → Security.' : code ? 'Provider sign-in could not finish. Try again.' : '';
  }), [notice, setNotice] = useState('');
  const [loginName, setLoginName] = useState(''), [password, setPassword] = useState(''), [setupToken, setSetupToken] = useState('');
  const [screen, setScreen] = useState<'login' | 'setup' | 'recover'>('login');
  const [passwordPolicy, setPasswordPolicy] = useState<PasswordPolicy | null>(null), [policyError, setPolicyError] = useState('');
  const policyId = useId();
  async function readPasswordPolicy() {
    setPolicyError('');
    try { const policy = await loadPasswordPolicy(); if (alive.current) setPasswordPolicy(policy); }
    catch (e) { if (alive.current) setPolicyError(e instanceof Error ? e.message : 'Password requirements are unavailable.'); }
  }
  const [recovery, setRecovery] = useState(recoveryLink);
  const [invalidRecovery] = useState(() => /(?:^#|&)(?:invite|reset)=/.test(window.location.hash) && !recoveryLink());
  const [flow, setFlow] = useState<Flow | null>(callbackFlow), [code, setCode] = useState('');
  const [passkeyPending, setPasskeyPending] = useState(false);
  const alive = useRef(true), operating = useRef(false), passkeyAbort = useRef<AbortController | null>(null);
  const authRequest = new URLSearchParams(window.location.search).get('authRequest');
  useEffect(() => { if (screen === 'setup') void readPasswordPolicy(); }, [screen]);
  async function reload() {
    setLoading(true); setError('');
    try { const value = await loadConfiguration(); if (alive.current) { setConfig(value); setFlow(current => current && !current.token ? { ...current, token: value.loginToken } : current); } }
    catch (e) { if (alive.current) setError(e instanceof Error ? e.message : 'Sign-in settings are unavailable.'); }
    finally { if (alive.current) setLoading(false); }
  }
  useEffect(() => {
    alive.current = true;
    void reload();
    if (recovery || invalidRecovery) { const url = new URL(window.location.href); url.hash = ''; window.history.replaceState(null, '', url); }
    return () => { alive.current = false; passkeyAbort.current?.abort(); };
  }, []);
  function restart() {
    setFlow(null); setCode(''); setPassword(''); setNotice('');
    const url = new URL(window.location.href);
    url.searchParams.delete('mfa'); url.searchParams.delete('enroll');
    window.history.replaceState(null, '', url);
  }
  useEffect(() => {
    if (!flow) return;
    const timer = window.setTimeout(() => { restart(); setError('Verification expired. Sign in again to restart.'); }, Math.max(0, flow.expiresAt - Date.now()));
    return () => window.clearTimeout(timer);
  }, [flow]);
  async function freshBinding(expected?: string) {
    const value = await loadConfiguration();
    if (alive.current) setConfig(value);
    if (expected && value.loginToken !== expected) { restart(); throw new Error('Verification expired. Sign in again to restart.'); }
    return value;
  }
  async function finish(result: any, binding: LoginConfig) {
    if (!alive.current) return;
    setPassword(''); setSetupToken('');
    if (result.mfaRequired) {
      if (!result.flowId) throw new Error('Verification could not start. Sign in again.');
      const next: Flow = { id: result.flowId, token: binding.loginToken, enrollment: Boolean(result.mfaEnrollmentRequired), expiresAt: expiry(result.expiresIn) };
      setFlow(next);
      if (next.enrollment) {
        await freshBinding(binding.loginToken);
        const enrollment = await send('/auth/mfa/enroll', { flowId: next.id, loginToken: binding.loginToken });
        if (alive.current) setFlow({ ...next, secret: enrollment.secret });
      }
      return;
    }
    if (result.redirectUrl) { window.location.assign(result.redirectUrl); return; }
    setRecovery(null); restart();
    await onAuthenticated();
  }
  async function act(work: () => Promise<void>) {
    if (operating.current) return;
    passkeyAbort.current?.abort();
    operating.current = true; setBusy(true); setError(''); setNotice('');
    try { await work(); }
    catch (e) {
      if (!alive.current) return;
      if (bindingExpired(e)) restart();
      setError(bindingExpired(e) ? 'Your sign-in session expired. Sign in again to restart verification.' : e instanceof DOMException && (e.name === 'NotAllowedError' || e.name === 'AbortError') ? 'Passkey sign-in was cancelled or timed out. You can try again.' : e instanceof Error ? e.message : 'Sign-in failed. Try again.');
    } finally { operating.current = false; if (alive.current) setBusy(false); }
  }
  function submit(event: FormEvent) {
    event.preventDefault();
    void act(async () => {
      const binding = await freshBinding(flow?.token);
      if (flow) {
        if (Date.now() >= flow.expiresAt) throw new Error('Verification expired. Sign in again to restart.');
        await finish(await send('/auth/mfa/finish', { loginToken: binding.loginToken, flowId: flow.id, code, enroll: flow.enrollment }), binding);
      } else if (recovery) {
        await finish(await send('/auth/recovery/finish', { ...recovery, password, loginToken: binding.loginToken }), binding);
      } else if (screen === 'recover') {
        const value = await send('/auth/recovery/start', { loginName, loginToken: binding.loginToken });
        if (alive.current) setNotice(value.message || 'If this account can recover its password, a recovery link will be sent.');
      } else {
        await finish(await send(screen === 'setup' ? '/auth/signup' : '/auth/password', screen === 'setup'
          ? { email: loginName, password, setupToken: setupToken || undefined, loginToken: binding.loginToken }
          : { loginName, password, authRequest, loginToken: binding.loginToken }), binding);
      }
    });
  }
  async function verifyPasskey(account: { userId: string } | { loginName: string }, controller: AbortController) {
    const binding = await freshBinding();
    controller.signal.throwIfAborted();
    const challenge = await send('/auth/passkeys/begin', { ...account, loginToken: binding.loginToken, authRequest });
    const expiresAt = expiry(challenge.expiresIn);
    const value = typeof challenge.publicKey === 'string' ? JSON.parse(challenge.publicKey) : challenge.publicKey;
    const credential = await navigator.credentials.get({ publicKey: assertionOptions(value), signal: controller.signal }) as PublicKeyCredential | null;
    if (!credential) throw new Error('Passkey sign-in cancelled.');
    if (Date.now() >= expiresAt) throw new Error('Passkey verification expired. Start passkey sign-in again.');
    await freshBinding(binding.loginToken);
    controller.signal.throwIfAborted();
    await finish(await send('/auth/passkeys/finish', { flowId: challenge.flowId, loginToken: binding.loginToken, credential: credentialJson(credential) }), binding);
  }
  async function passkey(userId?: string) {
    await act(async () => {
      const controller = new AbortController();
      passkeyAbort.current = controller; setPasskeyPending(true);
      try {
        const account = userId ? { userId } : loginName.trim() ? { loginName: loginName.trim() } : { userId: await discoverPasskey(controller.signal) };
        await verifyPasskey(account, controller);
      }
      finally {
        if (passkeyAbort.current === controller) passkeyAbort.current = null;
        if (alive.current) setPasskeyPending(false);
      }
    });
  }
  const normalLogin = !flow && !recovery && screen === 'login';
  const offerPasskey = Boolean(config?.configured && !loading && normalLogin && !busy);
  useEffect(() => {
    if (!offerPasskey) return;
    const controller = new AbortController();
    let stopped = false;
    void (async () => {
      try {
        if (!await window.PublicKeyCredential?.isConditionalMediationAvailable?.() || stopped) return;
        passkeyAbort.current = controller;
        const userId = await discoverPasskey(controller.signal, 'conditional');
        if (!stopped) await passkey(userId);
      } catch { /* Optional autofill must leave password and explicit passkey sign-in usable. */ }
      finally { if (passkeyAbort.current === controller) passkeyAbort.current = null; }
    })();
    return () => { stopped = true; controller.abort(); };
  }, [offerPasskey]);
  function changeScreen(next: typeof screen) { restart(); setScreen(next); setError(''); }
  return <main className="flex min-h-screen items-center justify-center bg-background p-6"><div className="grid w-full max-w-sm gap-5">
    <div><div className="mb-6 flex justify-center" role="img" aria-label="Hamster"><HamsterLogo size={40} /></div><h1 className="text-2xl font-semibold">{flow ? 'Verify sign-in' : recovery ? 'Reset password' : screen === 'setup' ? 'Create your account' : screen === 'recover' ? 'Recover your account' : 'Sign in'}</h1><p className="mt-2 text-sm text-muted-foreground">{flow ? flow.enrollment ? 'Set up your authenticator to finish signing in.' : 'Verify your authenticator code.' : recovery ? 'Choose your new password.' : screen === 'setup' ? 'Create your account.' : screen === 'recover' ? 'Request a password recovery link.' : 'Sign in to your workspace.'}</p></div>
    {(error || sessionError) && <p role="alert" className="text-sm text-destructive">{error || sessionError}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {invalidRecovery && <p role="alert" className="text-sm text-destructive">This recovery link is invalid. Request a new link to reset your password.</p>}
    {loading && <p role="status" className="text-sm">Loading sign-in options…</p>}
    {!loading && !config && <Button variant="secondary" onClick={() => void reload()}>Try again</Button>}
    {config && !loading && <>
      {!config.configured && <p role="status" className="text-sm">{config.local?.migrationRequired ? 'An administrator needs to migrate this installation’s accounts to its dedicated identity service.' : 'An administrator needs to configure this installation’s identity service.'}</p>}
      {config.configured && <form className="grid gap-4" onSubmit={submit} aria-label={flow ? 'Verify sign-in' : recovery ? 'Reset password' : screen === 'setup' ? 'Sign up' : screen === 'recover' ? 'Recover password' : 'Sign in'}>
        <fieldset disabled={busy} className="grid min-w-0 gap-4">
          {flow ? <>
            {flow.secret && <><Field label="Authenticator setup secret"><Input readOnly value={flow.secret} autoComplete="off" /></Field><p className="text-xs text-muted-foreground">Add this secret to your authenticator. Verification expires after five minutes.</p></>}
            {flow.enrollment && !flow.secret && <Button type="button" variant="secondary" onClick={() => void act(async () => {
              const binding = await freshBinding(flow.token);
              const enrollment = await send('/auth/mfa/enroll', { flowId: flow.id, loginToken: binding.loginToken });
              if (alive.current) setFlow({ ...flow, token: binding.loginToken, secret: enrollment.secret });
            })}>Set up authenticator</Button>}
            <Field label="Authenticator code"><Input autoFocus autoComplete="one-time-code" inputMode="numeric" pattern="[0-9]{6}" maxLength={6} value={code} onChange={e => setCode(e.target.value)} required /></Field>
            <Button type="submit" disabled={flow.enrollment && !flow.secret}>{busy ? 'Verifying…' : 'Verify'}</Button>
          </> : <>
            {!recovery && <Field label="Email"><Input type="email" name="email" autoFocus={normalLogin} autoComplete={normalLogin ? 'username webauthn' : 'username'} autoCapitalize="none" spellCheck={false} value={loginName} onChange={e => setLoginName(e.target.value)} required /></Field>}
            {screen !== 'recover' && <Field label={recovery ? 'New password' : 'Password'}><Input type="password" name="password" autoComplete={recovery || screen === 'setup' ? 'new-password' : 'current-password'} minLength={screen === 'setup' ? passwordPolicy?.minLength : undefined} maxLength={1024} aria-describedby={screen === 'setup' ? policyId : undefined} value={password} onChange={e => setPassword(e.target.value)} required /></Field>}
            {screen === 'setup' && <p id={policyId} role={policyError ? 'alert' : undefined} className="text-sm text-muted-foreground">{passwordPolicy ? passwordRequirements(passwordPolicy) : policyError || 'Loading password requirements…'}</p>}
            {screen === 'setup' && policyError && <Button type="button" variant="ghost" onClick={() => void readPasswordPolicy()}>Try again</Button>}
            {screen === 'setup' && config.setupTokenRequired && <Field label="Setup token"><Input type="password" autoComplete="off" value={setupToken} onChange={e => setSetupToken(e.target.value)} required /></Field>}
            <Button type="submit" disabled={screen === 'setup' && !passwordPolicy}>{busy ? 'Please wait…' : recovery ? 'Set password and sign in' : screen === 'recover' ? 'Send recovery link' : screen === 'setup' ? 'Create account' : 'Sign in'}</Button>
          </>}
        </fieldset>
      </form>}
      {config.configured && normalLogin && <Button variant="secondary" disabled={busy} onClick={() => void passkey()}>Sign in with passkey</Button>}
      {normalLogin && config.providers.map(provider => <Button key={`${provider.kind}:${provider.id}`} variant="secondary" disabled={busy} onClick={() => {
        if (provider.kind === 'federation') { window.location.assign(`/auth/login?provider=${encodeURIComponent(provider.id)}`); return; }
        void act(async () => { const binding = await freshBinding(); await finish(await send(`/auth/providers/${encodeURIComponent(provider.id)}`, { loginToken: binding.loginToken, authRequest }), binding); });
      }}>Continue with {provider.name}</Button>)}
      {normalLogin && config.mode === 'tenant' && !config.providers.some(p => p.kind === 'federation') && <Button variant="secondary" disabled={busy} onClick={() => window.location.assign('/auth/login')}>Sign in with your authority</Button>}
      {config.configured && normalLogin && <Button variant="ghost" disabled={busy} onClick={() => changeScreen('recover')}>Forgot password?</Button>}
      {config.configured && config.signupAvailable && normalLogin && <Button variant="ghost" disabled={busy} onClick={() => changeScreen('setup')}>Sign up</Button>}
      {(flow || screen !== 'login') && <Button variant="ghost" disabled={busy} onClick={() => changeScreen('login')}>{flow ? 'Restart sign-in' : 'Back to sign in'}</Button>}
      {passkeyPending && <Button variant="ghost" onClick={() => passkeyAbort.current?.abort()}>Cancel passkey sign-in</Button>}
    </>}
  </div></main>;
}
