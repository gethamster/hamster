import { useEffect, useRef, useState, type FormEvent } from 'react';
import { ArrowLeft, CircleAlert, CircleCheck, KeyRound, TriangleAlert } from 'lucide-react';
import { HamsterLogo } from '../components/HamsterLogo';
import { LoadingPulse } from '../components/LoadingPulse';
import { Button } from '../components/ui/button';
import { Separator } from '../components/ui/separator';
import { AuthField, AuthMessage } from './AuthField';
import { assertionOptions, bindingExpired, IdentityError, credentialJson, decode, expiry, loadConfiguration, loadPasswordPolicy, passwordRequirements, send, type LoginConfig, type PasswordPolicy } from './identity-client';
import { userMessage } from "../api-errors.mjs";
import { sendOnboardingEvent } from '../onboarding-beacon';
import { markInviteAccepted } from '../post-invite-connect.mjs';
import { PRODUCT_NAME } from '../product-name.mjs';

/** The server's sentences for a join link it will not take, for the redirected sign-ins. */
const INVITATION_LINK_DEAD = 'This invitation link no longer works. Sign in if you already joined, or ask an administrator for a new invitation.';
const INVITATION_OTHER_ACCOUNT = 'This invitation is for another account. Sign in with the account that uses the invited email address.';
const SIGN_IN_EXPIRED = 'Your sign-in expired. Start sign-in again.';
const PASSKEY_CANCELLED = 'Passkey sign-in cancelled or timed out. Try again, or use your password.';
const SSO_ACCESS_DENIED_KEY = 'studio:sso-access-denied';
const AUTO_SSO_ATTEMPTED_KEY = 'studio:auto-sso-attempted';
const LAST_SIGN_IN_METHOD_KEY = 'studio:last-sign-in-method';
type SignInMethod = 'sso' | 'passkey' | 'password';
function readSsoAccessDenied(): boolean {
  try { return sessionStorage.getItem(SSO_ACCESS_DENIED_KEY) === '1'; } catch { return false; }
}
function markSsoAccessDenied() {
  try { sessionStorage.setItem(SSO_ACCESS_DENIED_KEY, '1'); } catch {}
}
function clearSsoAccessDenied() {
  try { sessionStorage.removeItem(SSO_ACCESS_DENIED_KEY); } catch {}
}
function readAutoSsoAttempted(): boolean {
  try { return sessionStorage.getItem(AUTO_SSO_ATTEMPTED_KEY) === '1'; } catch { return false; }
}
function markAutoSsoAttempted() {
  try { sessionStorage.setItem(AUTO_SSO_ATTEMPTED_KEY, '1'); } catch {}
}
function clearAutoSsoAttempted() {
  try { sessionStorage.removeItem(AUTO_SSO_ATTEMPTED_KEY); } catch {}
}
function readLastSignInMethod(): SignInMethod | null {
  try {
    const value = localStorage.getItem(LAST_SIGN_IN_METHOD_KEY);
    return value === 'sso' || value === 'passkey' || value === 'password' ? value : null;
  } catch { return null; }
}
function saveLastSignInMethod(method: SignInMethod) {
  try { localStorage.setItem(LAST_SIGN_IN_METHOD_KEY, method); } catch {}
}
function clearLastSignInMethod() {
  try { localStorage.removeItem(LAST_SIGN_IN_METHOD_KEY); } catch {}
}
function providerFailureMessage(code: string): string {
  switch (code) {
    case 'accessDenied': return 'This account doesn’t have access to this instance. Ask an administrator for access.';
    case 'cancelled': return 'Sign-in was cancelled. Choose a sign-in method to continue.';
    case 'expired': return SIGN_IN_EXPIRED;
    case 'unavailable': return 'The sign-in service is unavailable. Try again in a few minutes.';
    case 'existingAccount': return 'An account with this email already exists. Sign in, then connect the provider in Settings → Security.';
    case 'invitationLinkDead': return INVITATION_LINK_DEAD;
    case 'invitationOtherAccount': return INVITATION_OTHER_ACCOUNT;
    default: return code ? 'Sign-in couldn’t finish. Start sign-in again.' : '';
  }
}
function signInReturnPath(): string {
  const url = new URL(window.location.href);
  const next = url.searchParams.get('next');
  if (next?.startsWith('/') && !next.startsWith('//') && !next.includes('\\')
    && !/^\/(?:%2f|%5c)/i.test(next) && !/[\u0000-\u001f\u007f-\u009f]/.test(next)
    && new URL(next, url.origin).origin === url.origin) return next;
  for (const key of ['identityError', 'mfa', 'enroll', 'sso']) url.searchParams.delete(key);
  const fragment = /(?:^#|&)(?:invite|reset|setup|join)=/.test(url.hash) ? '' : url.hash;
  return url.pathname + url.search + fragment;
}
type Recovery = { subject: string; code: string; emailCode?: string; invite?: true };
type Flow = { id: string; token: string; enrollment: boolean; expiresAt: number; secret?: string };
function subjectAndCode(value: string | null): Recovery | null {
  const at = value?.indexOf(':') ?? -1;
  return value && at > 0 ? { subject: value.slice(0, at), code: value.slice(at + 1) } : null;
}
function recoveryLink(): Recovery | null {
  try {
    const hash = new URLSearchParams(window.location.hash.slice(1));
    const invite = hash.get('invite');
    // Emailed invitations carry `subject:code`; private links use base64url, with no colon.
    const emailed = subjectAndCode(invite);
    if (emailed) return { ...emailed, invite: true };
    if (invite) {
      const value = JSON.parse(new TextDecoder().decode(decode(invite)));
      if (typeof value.subject === 'string' && typeof value.code === 'string') return value;
    }
    const reset = subjectAndCode(hash.get('reset'));
    if (reset) return reset;
  } catch { /* Invalid recovery links are handled without exposing their contents. */ }
  return null;
}
/** The `#invite=` or `#reset=` link in the address: its recovery, whether it is an invitation
 * (both the emailed code and a private link), or `invalid` when it does not parse. */
type RecoveryLink = { recovery: Recovery | null; invitation: boolean; invalid: boolean };
const noLink: RecoveryLink = { recovery: null, invitation: false, invalid: false };
function recoveryFragment(): RecoveryLink {
  const keys = new URLSearchParams(window.location.hash.slice(1));
  const invitation = keys.has('invite');
  if (!invitation && !keys.has('reset')) return noLink;
  const recovery = recoveryLink();
  return { recovery, invitation, invalid: !recovery };
}
/** The server's codes for a link whose code the identity service will not take. */
const DEAD_LINK_CODES: Record<string, true> = { code_invalid_or_expired: true, invitation_link_dead: true };
/** A `#join=<user>:<token>` link: an invitation to an account that already exists. Its token is
 * held for the next sign-in from this browser, which joins only as that account. */
type Join = { subject: string; code: string };
/** The join link in the address: its token, `invalid` when it does not parse, or null. */
function joinFragment(): Join | 'invalid' | null {
  const keys = new URLSearchParams(window.location.hash.slice(1));
  if (!keys.has('join')) return null;
  return subjectAndCode(keys.get('join')) ?? 'invalid';
}
/** The server's codes that end a held join link: the next sign-in is an ordinary one. A
 * sign-in as another account keeps it, so the invited account's sign-in carries it again. */
const JOIN_ENDED_CODES: Record<string, true> = { invitation_link_dead: true };
function clearFragment() {
  const url = new URL(window.location.href); url.hash = ''; window.history.replaceState(null, '', url);
}
/** Removes search parameters from the address without a new history entry. */
function dropFromAddress(...keys: string[]) {
  const url = new URL(window.location.href);
  for (const key of keys) url.searchParams.delete(key);
  window.history.replaceState(null, '', url);
}
// The local installer opens `#setup=CODE`; a fragment never reaches server logs.
function setupLink(): string {
  const value = new URLSearchParams(window.location.hash.slice(1)).get('setup') ?? '';
  return /^[\w.~-]{1,512}$/.test(value) ? value : '';
}
function callbackFlow(): Flow | null {
  const params = new URLSearchParams(window.location.search);
  const id = params.get('mfa');
  return id ? { id, token: '', enrollment: params.get('enroll') === '1', expiresAt: expiry() } : null;
}
export function Login({ onAuthenticated, sessionError = '', expiredNotice = '', signedOut = false, onClearSignedOut }: {
  onAuthenticated: () => Promise<void>; sessionError?: string; expiredNotice?: string; signedOut?: boolean; onClearSignedOut?: () => void;
}) {
  const [config, setConfig] = useState<LoginConfig | null>(null);
  const [providerFailure, setProviderFailure] = useState(() => new URLSearchParams(window.location.search).get('identityError') || '');
  const [wantAutoSso] = useState(() => new URLSearchParams(window.location.search).get('sso') === '1');
  const [autoSsoAlreadyAttempted] = useState(() => readAutoSsoAttempted());
  const [lastMethod] = useState<SignInMethod | null>(() => {
    const hasIdentityError = Boolean(new URLSearchParams(window.location.search).get('identityError'));
    const saved = readLastSignInMethod();
    if (saved === 'sso' && (hasIdentityError || readSsoAccessDenied())) {
      clearLastSignInMethod();
      return null;
    }
    return saved;
  });
  const [loading, setLoading] = useState(true), [busy, setBusy] = useState(false), [error, setError] = useState(() => providerFailureMessage(new URLSearchParams(window.location.search).get('identityError') || '')), [notice, setNotice] = useState('');
  const [passwordLoginFailed, setPasswordLoginFailed] = useState(false);
  const [loginName, setLoginName] = useState(''), [password, setPassword] = useState(''), [setupToken, setSetupToken] = useState(setupLink);
  const [screen, setScreen] = useState<'login' | 'setup' | 'recover'>(() => setupLink() ? 'setup' : 'login');
  const [passwordPolicy, setPasswordPolicy] = useState<PasswordPolicy | null>(null), [policyError, setPolicyError] = useState('');

  const [passwordError, setPasswordError] = useState('');
  const passwordInput = useRef<HTMLInputElement>(null);
  const [codeError, setCodeError] = useState('');
  const codeInput = useRef<HTMLInputElement>(null);

  async function readPasswordPolicy() {
    setPolicyError('');
    try { const policy = await loadPasswordPolicy(); if (alive.current) setPasswordPolicy(policy); }
    catch (e) { if (alive.current) setPolicyError(userMessage(e, 'Password requirements are unavailable. Refresh the page.')); }
  }

  const [link, setLink] = useState(noLink);
  const joinCode = useRef<Join | null>(null), [joining, setJoining] = useState(false), [invalidJoin, setInvalidJoin] = useState(false);
  function forgetJoin() { joinCode.current = null; setJoining(false); }
  const { recovery, invitation, invalid: invalidRecovery } = link;

  const [flow, setFlow] = useState<Flow | null>(callbackFlow), [code, setCode] = useState('');
  const [passkeyPending, setPasskeyPending] = useState(false);
  const alive = useRef(true), operating = useRef(false), navigating = useRef(false), passkeyAbort = useRef<AbortController | null>(null);
  const authRequest = new URLSearchParams(window.location.search).get('authRequest');
  useEffect(() => { sendOnboardingEvent('login_viewed'); }, []);
  useEffect(() => { if (screen === 'setup' || recovery) void readPasswordPolicy(); }, [screen, recovery]);
  async function reload() {
    setLoading(true);
    try {
      const value = await loadConfiguration();
      if (alive.current) {
        setConfig(value);
        const ssoOnlyConfig = value.configured && value.methods?.password === false && value.methods?.passkey === false && value.providers.length === 1;
        const effectiveFailure = providerFailure || (ssoOnlyConfig && readSsoAccessDenied() ? 'accessDenied' : '');
        if (effectiveFailure && effectiveFailure !== providerFailure) setProviderFailure(effectiveFailure);
        setError(providerFailureMessage(effectiveFailure));
        if (!value.setupAvailable && !value.signupAvailable) setScreen(current => current === 'setup' ? 'login' : current);
        setFlow(current => current && !current.token ? { ...current, token: value.loginToken } : current);
      }
    }
    catch (e) { if (alive.current) setError(userMessage(e, 'Sign-in settings are unavailable. Refresh the page.')); }
    finally { if (alive.current) setLoading(false); }
  }
  useEffect(() => {
    alive.current = true;
    if (!openLink() && setupToken) clearFragment();
    void reload();
    if (!wantAutoSso) clearAutoSsoAttempted();
    // The provider failure and auto-SSO handoff are now held in state, so reloading does not replay them.
    dropFromAddress('identityError', 'sso');
    // A link pasted into this open tab changes only the fragment.
    const openPastedLink = () => { openLink(); };
    window.addEventListener('hashchange', openPastedLink);
    return () => { alive.current = false; passkeyAbort.current?.abort(); window.removeEventListener('hashchange', openPastedLink); };
  }, []);
  /** An `#invite=` or `#reset=` link in the address replaces whatever step was open with the
   * password entry for that link, on page load and when only the fragment changes. */
  function openLink(): boolean {
    const join = joinFragment();
    if (join) {
      restart(); setScreen('login'); setProviderFailure(''); setLink(noLink); clearFragment();
      forgetJoin(); setInvalidJoin(join === 'invalid'); setError('');
      if (join !== 'invalid') { joinCode.current = join; setJoining(true); }
      return true;
    }
    const pasted = recoveryFragment();
    if (!pasted.recovery && !pasted.invalid) return false;
    restart();
    setScreen('login'); setError(''); setProviderFailure(''); setLink(pasted);
    clearFragment();
    return true;
  }
  function restart() {
    setFlow(null); setCode(''); setPassword(''); setNotice('');
    setPasswordLoginFailed(false);
    setPasswordError('');
    setCodeError('');

    dropFromAddress('mfa', 'enroll', 'identityError', 'sso');
  }
  useEffect(() => {
    if (!flow) return;
    const timer = window.setTimeout(() => { restart(); setError(SIGN_IN_EXPIRED); }, Math.max(0, flow.expiresAt - Date.now()));
    return () => window.clearTimeout(timer);
  }, [flow]);
  async function freshBinding(expected?: string) {
    const value = await loadConfiguration();
    if (alive.current) setConfig(value);
    if (expected && value.loginToken !== expected) { restart(); throw new Error(SIGN_IN_EXPIRED); }
    // Each sign-in carries the held join token under its own binding.
    if (joinCode.current) await send('/auth/join', { ...joinCode.current, loginToken: value.loginToken });
    return value;
  }
  // A join link that no longer works says so before anyone signs in.
  useEffect(() => {
    const join = joinCode.current, loginToken = config?.loginToken;
    if (!joining || !join || !loginToken) return;
    void send('/auth/join', { ...join, loginToken }).catch(e => {
      if (!alive.current || !(e instanceof IdentityError) || !e.code || !JOIN_ENDED_CODES[e.code]) return;
      forgetJoin(); setError(e.message);
    });
  }, [joining, config?.loginToken]);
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
    if (result.redirectUrl) {
      clearSsoAccessDenied();
      if (invitation || joinCode.current) markInviteAccepted(window.sessionStorage);
      navigating.current = true;
      // A return to this same page at a `#` link only moves within the document, so load it again.
      const to = new URL(result.redirectUrl, window.location.href);
      const here = window.location;
      const sameDocument = Boolean(to.hash) && to.origin === here.origin && to.pathname === here.pathname && to.search === here.search;
      window.location.assign(result.redirectUrl);
      if (sameDocument) window.location.reload();
      return;
    }
    clearSsoAccessDenied();
    clearAutoSsoAttempted();
    if (invitation || joinCode.current) markInviteAccepted(window.sessionStorage);
    setLink(noLink); restart(); forgetJoin();
    await onAuthenticated();
  }
  async function act(work: () => Promise<void>) {
    if (operating.current) return;
    passkeyAbort.current?.abort();
    operating.current = true; setBusy(true); setError(''); setNotice(''); setProviderFailure('');
    setPasswordLoginFailed(false);
    setPasswordError('');
    setCodeError('');
    try { await work(); }
    catch (e) {
      if (!alive.current) return;
      if (e instanceof IdentityError
        && (e.code === 'password_policy' || e.code === 'authenticator_code')) {
        const passwordRefusal = e.code === 'password_policy';
        const input = passwordRefusal ? passwordInput : codeInput;
        if (passwordRefusal) setPasswordError(e.message);
        else setCodeError(e.message);
        requestAnimationFrame(() => {
          if (!alive.current) return;
          input.current?.focus();
          input.current?.select();
        });
        return;
      }
      if (bindingExpired(e)) restart();
      // Sign-in's access-denied answer, from a reset too: no password entry invites a retry.
      if (e instanceof IdentityError && e.code === 'access_denied') {
        setProviderFailure('accessDenied');
        setLink(noLink);
      }
      // A dead link lands on sign-in, its sentence in the slot a redirected sign-in failure uses.
      if (e instanceof IdentityError && e.code && DEAD_LINK_CODES[e.code]) { restart(); setLink(noLink); }
      if (e instanceof IdentityError && e.code && JOIN_ENDED_CODES[e.code]) forgetJoin();
      setError(bindingExpired(e) ? SIGN_IN_EXPIRED : e instanceof DOMException && (e.name === 'NotAllowedError' || e.name === 'AbortError') ? PASSKEY_CANCELLED : userMessage(e, 'Sign-in failed. Try again.'));
    } finally { operating.current = false; if (alive.current && !navigating.current) setBusy(false); }
  }
  function submit(event: FormEvent) {
    event.preventDefault();
    void act(async () => {
      const binding = await freshBinding(flow?.token);
      if (flow) {
        if (Date.now() >= flow.expiresAt) throw new Error(SIGN_IN_EXPIRED);
        await finish(await send('/auth/mfa/finish', { loginToken: binding.loginToken, flowId: flow.id, code, enroll: flow.enrollment }), binding);
      } else if (recovery) {
        await finish(await send('/auth/recovery/finish', { ...recovery, password, loginToken: binding.loginToken }), binding);
      } else if (screen === 'recover') {
        const value = await send('/auth/recovery/start', { loginName, loginToken: binding.loginToken });
        if (alive.current) setNotice(value.message || 'Check your email.');
      } else if (screen === 'setup') {
        await finish(await send('/auth/signup', { email: loginName, password, setupToken: setupToken || undefined, loginToken: binding.loginToken }), binding);
      } else {
        try {
          const result = await send('/auth/password', { loginName, password, authRequest, returnPath: signInReturnPath(), loginToken: binding.loginToken });
          saveLastSignInMethod('password');
          clearAutoSsoAttempted();
          await finish(result, binding);
        } catch (e) {
          if (alive.current && !bindingExpired(e) && !(e instanceof IdentityError && e.code === 'access_denied')) {
            setPasswordLoginFailed(true);
          }
          throw e;
        }
      }
    });
  }
  async function requestPasskey(controller: AbortController, mediation: CredentialMediationRequirement) {
    if (!window.PublicKeyCredential || !navigator.credentials) throw new Error('Passkeys are unavailable in this browser. Use your password or another sign-in option.');
    const binding = await freshBinding();
    controller.signal.throwIfAborted();
    const account = mediation !== 'conditional' && loginName.trim() ? { loginName: loginName.trim() } : {};
    const challenge = await send('/auth/passkeys/begin', { ...account, loginToken: binding.loginToken, authRequest, returnPath: signInReturnPath() });
    controller.signal.throwIfAborted();
    const expiresAt = expiry(challenge.expiresIn);
    const value = typeof challenge.publicKey === 'string' ? JSON.parse(challenge.publicKey) : challenge.publicKey;
    const credential = await navigator.credentials.get({ publicKey: assertionOptions(value), mediation, signal: controller.signal }) as PublicKeyCredential | null;
    if (!credential) throw new Error(PASSKEY_CANCELLED);
    controller.signal.throwIfAborted();
    if (Date.now() >= expiresAt) throw new Error('Passkey verification expired. Start passkey sign-in again.');
    return { binding, flowId: challenge.flowId, credential };
  }
  async function finishPasskey(attempt: Awaited<ReturnType<typeof requestPasskey>>, signal?: AbortSignal) {
    await freshBinding(attempt.binding.loginToken);
    signal?.throwIfAborted();
    const result = await send('/auth/passkeys/finish', { flowId: attempt.flowId, loginToken: attempt.binding.loginToken, credential: credentialJson(attempt.credential) });
    saveLastSignInMethod('passkey');
    clearAutoSsoAttempted();
    await finish(result, attempt.binding);
  }
  async function passkey() {
    await act(async () => {
      const controller = new AbortController();
      passkeyAbort.current = controller; setPasskeyPending(true);
      try { await finishPasskey(await requestPasskey(controller, 'optional'), controller.signal); }
      finally {
        if (passkeyAbort.current === controller) passkeyAbort.current = null;
        if (alive.current) setPasskeyPending(false);
      }
    });
  }
  const normalLogin = !flow && !recovery && screen === 'login';
  // The ended session's notice belongs to sign-in itself, not to account creation, recovery or a
  // link's step.
  const sessionMessage = sessionError || (normalLogin && !joining ? expiredNotice : '');
  const passwordEnabled = Boolean(config?.configured && config.methods?.password !== false);
  const passkeyEnabled = Boolean(config?.configured && config.methods?.passkey !== false);
  const accessDenied = providerFailure === 'accessDenied';
  const ssoOnly = Boolean(config?.configured && !passwordEnabled && !passkeyEnabled && config.providers.length === 1);
  const onlyProvider = config?.configured && config.providers.length === 1 ? config.providers[0] : undefined;
  const hybridHosted = Boolean(normalLogin && config?.configured && config.identityMode === 'hosted' && config.providers.length > 0 && (passwordEnabled || passkeyEnabled));
  const showSignedOut = Boolean(signedOut && ssoOnly && onlyProvider && normalLogin && !joining && !invalidRecovery && !invalidJoin && !providerFailure && !error);
  const canAutoRedirect = Boolean(!loading && ssoOnly && onlyProvider && normalLogin && !joining && !invalidRecovery && !invalidJoin && !providerFailure && !error && !signedOut);
  const canAutoSso = Boolean(
    !loading && wantAutoSso && !autoSsoAlreadyAttempted
    && onlyProvider && (hybridHosted || ssoOnly || config?.providers.length === 1)
    && normalLogin && !joining && !invalidRecovery && !invalidJoin
    && !providerFailure && !error && !readSsoAccessDenied() && !signedOut,
  );
  const autoRedirecting = canAutoRedirect || canAutoSso;
  const autoRedirected = useRef(false);
  useEffect(() => {
    if (ssoOnly && accessDenied) markSsoAccessDenied();
  }, [ssoOnly, accessDenied]);
  const offerPasskey = Boolean(passkeyEnabled && !loading && normalLogin && !busy && !providerFailure && !autoRedirecting);
  useEffect(() => {
    if (!offerPasskey) return;
    const controller = new AbortController();
    passkeyAbort.current = controller;
    void (async () => {
      try {
        if (!await window.PublicKeyCredential?.isConditionalMediationAvailable?.() || controller.signal.aborted) return;
        const attempt = await requestPasskey(controller, 'conditional');
        if (controller.signal.aborted) return;
        if (passkeyAbort.current === controller) passkeyAbort.current = null;
        await act(() => finishPasskey(attempt));
      } catch { /* Optional autofill must leave password and explicit passkey sign-in usable. */ }
      finally { if (passkeyAbort.current === controller) passkeyAbort.current = null; }
    })();
    return () => controller.abort();
  }, [offerPasskey]);
  function changeScreen(next: typeof screen) {
    restart(); setLink(noLink); setScreen(next); setError(''); setProviderFailure('');
  }
  // A refused invitation or reset code leaves its password entry; the person returns to sign-in.
  const backToSignIn = flow || screen === 'recover' || Boolean(recovery && error);
  const instanceName = config?.instance?.name || PRODUCT_NAME;
  const recoveryTitle = invitation ? `You’re invited to ${instanceName}` : 'Reset password';
  const title = flow ? 'Verify your sign-in' : recovery ? recoveryTitle : screen === 'setup' ? 'Create your account' : screen === 'recover' ? 'Recover your account' : joining ? `Join ${instanceName}` : showSignedOut ? `Signed out of ${instanceName}` : `Sign in to ${instanceName}`;
  const recoverySubtitle = invitation ? 'Choose a password to finish signing in.' : 'Choose a new password to finish signing in.';
  const subtitle = flow ? flow.enrollment ? 'Set up your authenticator to finish signing in.' : 'Enter the code from your authenticator.'
    : recovery ? recoverySubtitle : screen === 'recover' ? 'Enter your email and we’ll send you a link to reset your password.'
    : joining && screen === 'login' ? 'Sign in with your existing account to accept the invitation.'
    : showSignedOut ? 'Sign in again or switch accounts to continue.' : '';
  const newPassword = screen === 'setup' || !!recovery;
  const passwordHint = passwordPolicy
    ? passwordRequirements(passwordPolicy)
    : policyError || 'Loading password requirements…';
  // A failed reload only matters while no policy is loaded; an earlier policy still describes the field.
  const policyFailed = newPassword && !passwordPolicy && !!policyError;
  const authority = normalLogin && config?.mode === 'tenant' && !config.providers.some(p => p.kind === 'federation');
  const hamster = normalLogin ? config?.providers.find(provider => provider.name === 'Hamster') : undefined;
  const continueWithProvider = (provider: { id: string; kind?: string }, useAnotherAccount = false) => {
    clearSsoAccessDenied();
    saveLastSignInMethod('sso');
    if (provider.kind === 'federation') {
      if (joinCode.current) markInviteAccepted(window.sessionStorage);
      window.location.assign(`/auth/login?provider=${encodeURIComponent(provider.id)}&next=${encodeURIComponent(signInReturnPath())}`);
      return;
    }
    void act(async () => { const binding = await freshBinding(); await finish(await send(`/auth/providers/${encodeURIComponent(provider.id)}`, { loginToken: binding.loginToken, authRequest, returnPath: signInReturnPath(), ...(useAnotherAccount ? { useAnotherAccount: true } : {}) }), binding); });
  };
  useEffect(() => {
    if (!autoRedirecting || !onlyProvider || autoRedirected.current || operating.current) return;
    autoRedirected.current = true;
    if (canAutoSso) {
      markAutoSsoAttempted();
      continueWithProvider(onlyProvider, false);
    } else {
      continueWithProvider(onlyProvider, config?.useAnotherAccount === true);
    }
  }, [autoRedirecting, canAutoSso, onlyProvider, config?.useAnotherAccount]);
  const effectiveLastMethod: SignInMethod | null = lastMethod === 'sso' && (providerFailure || readSsoAccessDenied()) ? null : lastMethod;
  const canPromote = Boolean(normalLogin && !joining && !showSignedOut && !accessDenied && config?.configured);
  const promoteSso = Boolean(canPromote && effectiveLastMethod === 'sso' && config!.providers.length > 0 && passwordEnabled);
  const promotePasskey = Boolean(canPromote && effectiveLastMethod === 'passkey' && passkeyEnabled && passwordEnabled);
  const workspaceOwnerDivider = Boolean(hybridHosted && config?.providers.length === 1 && hamster);
  const providerDividerLabel = workspaceOwnerDivider ? 'Workspace owner?' : 'or';
  // Mark the last-used method only when there is another method to choose instead.
  const methodCount = [passwordEnabled, passkeyEnabled, (config?.providers.length ?? 0) > 0, authority].filter(Boolean).length;
  const taggedMethod = canPromote && methodCount > 1 ? effectiveLastMethod : null;
  // A tag on the button's top-right edge: absolute, so the button keeps its height and centred label.
  // Its text stays inside the button, so it is part of the button's accessible name.
  const lastUsedTag = (method: SignInMethod) => taggedMethod === method
    ? <span className="pointer-events-none absolute -top-2 right-4 rounded-full border border-stroke-strong bg-surface-panel px-1.5 text-[0.6875rem] leading-4 font-semibold text-foreground">Last used</span>
    : null;
  const tagged = (method: SignInMethod) => taggedMethod === method ? 'relative' : undefined;
  const showForm = config?.configured && !accessDenied && !showSignedOut && (!normalLogin || passwordEnabled);
  const alternatives = normalLogin && config && !showSignedOut && (passkeyEnabled || config.providers.length > 0 || authority);
  const showHostedSsoHint = Boolean(passwordLoginFailed && error && hybridHosted && !accessDenied);
  // Text links sit on a 20px text line (no border, which would make them 22px and push the row);
  // a 4px overlay lifts the hit area past the 24px target minimum without moving the layout.
  const textLink = 'relative h-auto border-0 p-0 after:absolute after:-inset-1';
  // The filled submit paints under its transparent border so its edges meet the bordered inputs above it.
  const submitButton = 'mt-2 bg-clip-border';
  const signInForm = showForm && config ? <form onSubmit={submit} aria-label={flow ? 'Verify sign-in' : recovery ? 'Reset password' : screen === 'setup' ? 'Sign up' : screen === 'recover' ? 'Recover password' : 'Sign in'}>
    <fieldset
      disabled={busy}
      aria-describedby={!passwordError && !codeError && (error || sessionMessage)
        ? 'signin-error' : undefined}
      className="grid min-w-0 gap-4">
      {flow ? <>
        {flow.secret && <AuthField label="Authenticator setup secret" readOnly value={flow.secret} autoComplete="off" spellCheck={false} className="font-mono" hint="Add this secret to your authenticator. Verification expires after five minutes." />}
        {flow.enrollment && !flow.secret && <Button type="button" variant="outline" size="lg" onClick={() => void act(async () => {
          const binding = await freshBinding(flow.token);
          const enrollment = await send('/auth/mfa/enroll', { flowId: flow.id, loginToken: binding.loginToken });
          if (alive.current) setFlow({ ...flow, token: binding.loginToken, secret: enrollment.secret });
        })}>Set up authenticator</Button>}
        {/* Password managers fill the username into the first text field; give them this one so the code field stays empty. */}
        <input type="text" name="username" autoComplete="username" value={loginName} readOnly hidden />
        <AuthField label="Authenticator code" autoFocus ref={codeInput}
          name="one-time-code" autoComplete="one-time-code" inputMode="numeric"
          pattern="[0-9]{6}" maxLength={6} spellCheck={false}
          className="tracking-[0.2em] tabular-nums" value={code}
          onChange={e => { setCode(e.target.value); setCodeError(''); }} required
          hint={codeError} hintError={!!codeError} />
        <Button type="submit" size="lg" className={submitButton} disabled={flow.enrollment && !flow.secret}>{busy ? 'Verifying…' : 'Verify'}</Button>
      </> : <>
        {!recovery && <AuthField label="Email" type="email" name="email" inputMode="email" autoFocus={normalLogin && !promoteSso && !promotePasskey} autoComplete={normalLogin ? 'username webauthn' : 'username'} autoCapitalize="none" spellCheck={false} value={loginName} onChange={e => setLoginName(e.target.value)} required />}
        {/* Keyed by screen so a password revealed on sign-in is masked again on sign-up. */}
        {screen !== 'recover' && <AuthField
          key={screen}
          label={recovery ? 'New password' : 'Password'}
          type="password"
          ref={passwordInput}
          name={newPassword ? 'new-password' : 'password'}
          autoComplete={newPassword ? 'new-password' : 'current-password'}
          maxLength={1024}
          value={password}
          onChange={e => { setPassword(e.target.value); setPasswordError(''); }}
          required
          action={normalLogin && <Button type="button" variant="link" className={`${textLink} font-normal text-muted-foreground hover:text-foreground focus-visible:text-foreground`} onClick={() => changeScreen('recover')}>Forgot password?</Button>}
          hint={passwordError ? <>
            {passwordError}
            {newPassword && <span className="mt-2 block text-muted-foreground">{passwordHint}</span>}
          </> : newPassword && passwordHint}
          hintError={!!passwordError || policyFailed} />}
        {policyFailed && <Button type="button" variant="ghost" size="sm" className="justify-self-start" onClick={() => void readPasswordPolicy()}>Try again</Button>}
        {screen === 'setup' && config.setupTokenRequired && <AuthField label="Setup code" type="password" name="setup-token" autoComplete="off" value={setupToken} onChange={e => setSetupToken(e.target.value)} required />}
        <Button type="submit" variant={normalLogin && (promoteSso || promotePasskey) ? 'outline' : 'default'} size="lg" className={`${submitButton} ${normalLogin ? tagged('password') ?? '' : ''}`} disabled={newPassword && !passwordPolicy}>{busy ? 'Working…' : recovery ? 'Set password and sign in' : screen === 'recover' ? 'Send recovery link' : screen === 'setup' ? 'Create account' : 'Sign in'}{normalLogin && lastUsedTag('password')}</Button>
      </>}
    </fieldset>
  </form> : null;
  return <main className="flex min-h-dvh flex-col items-center justify-center bg-surface-page px-5 py-10">
    <div className="mb-8" role="img" aria-label="Hamster"><HamsterLogo size={40} /></div>
    <section className="grid w-full max-w-100 gap-6 rounded-2xl border border-border bg-surface-panel p-6 sm:p-8">
    <header className="grid gap-1">
      <h1 tabIndex={-1} className="text-title-compact font-semibold tracking-tight text-balance">{title}</h1>
      {subtitle && <p className="text-sm text-muted-foreground text-pretty">{subtitle}</p>}
    </header>
    {!passwordError && !codeError && (error || sessionMessage) &&
      <AuthMessage
        id="signin-error"
        tone={error || sessionError ? 'error' : 'warning'}
        icon={error || sessionError ? CircleAlert : TriangleAlert}>
        {error || sessionMessage}
        {showHostedSsoHint && (
          <span className="mt-1 block text-xs text-muted-foreground">
            {hamster
              ? `Have a Hamster platform account? Use Continue with Hamster ${promoteSso ? 'above' : 'below'}.`
              : `Have a ${config!.providers[0].name} account? Use Continue with ${config!.providers[0].name} ${promoteSso ? 'above' : 'below'}.`}
          </span>
        )}
      </AuthMessage>}
    {notice && <AuthMessage tone="notice" icon={CircleCheck}>{notice}</AuthMessage>}
    {invalidJoin && !error && <AuthMessage tone="error" icon={CircleAlert}>{INVITATION_LINK_DEAD}</AuthMessage>}
    {invalidRecovery && <AuthMessage tone="error" icon={CircleAlert}>This recovery link no longer works. Request a new link to reset your password.</AuthMessage>}
    {loading && <LoadingPulse label="Loading sign-in options…" />}
    {!loading && !config && <Button variant="outline" size="lg" onClick={() => void reload()}>Try again</Button>}
    {config && !loading && <>
      {!config.configured && <p role="status" className="text-sm text-muted-foreground">{config.local?.migrationRequired ? 'An administrator needs to migrate this installation’s accounts to its dedicated identity service.' : 'An administrator needs to configure this installation’s identity service.'}</p>}
      {normalLogin && config.configured && !passwordEnabled && !alternatives && !showSignedOut && <p role="status" className="text-sm text-muted-foreground">No sign-in methods are enabled. Ask an administrator to enable sign-in.</p>}
      {showSignedOut && onlyProvider && <div className="grid gap-3">
        <Button size="lg" autoFocus disabled={busy} onClick={() => { onClearSignedOut?.(); continueWithProvider(onlyProvider, false); }}>Sign in</Button>
        <Button variant="outline" size="lg" disabled={busy} onClick={() => { onClearSignedOut?.(); continueWithProvider(onlyProvider, true); }}>Switch account</Button>
      </div>}
      {autoRedirecting && busy && onlyProvider && <LoadingPulse label={`Redirecting to ${onlyProvider.name}…`} />}
      {accessDenied && <div className="grid gap-3">
        {ssoOnly && onlyProvider ? (
          <Button size="lg" autoFocus disabled={busy} onClick={() => continueWithProvider(onlyProvider, true)}>Switch account</Button>
        ) : <>
          {hamster && <Button size="lg" autoFocus disabled={busy} onClick={() => continueWithProvider(hamster, true)}>Use another Hamster account</Button>}
          <Button variant="outline" size="lg" disabled={busy} onClick={() => changeScreen('login')}>Back to sign in</Button>
        </>}
      </div>}
      {!(autoRedirecting && busy) && (promoteSso ? <>
        <div className="grid gap-3">
          {config.providers.map((provider, index) => (
            <Button key={`${provider.kind}:${provider.id}`} variant={index === 0 ? 'default' : 'outline'} size="lg" className={index === 0 ? tagged('sso') : undefined} disabled={busy} onClick={() => continueWithProvider(provider, config.useAnotherAccount === true)}>
              Continue with {provider.name}
              {index === 0 && lastUsedTag('sso')}
            </Button>
          ))}
          {authority && <Button variant="outline" size="lg" disabled={busy} onClick={() => window.location.assign(`/auth/login?next=${encodeURIComponent(signInReturnPath())}`)}>Sign in with your authority</Button>}
        </div>
        <div className="grid grid-cols-[1fr_auto_1fr] items-center gap-3 text-xs text-muted-foreground"><Separator aria-hidden="true" />or sign in with email<Separator aria-hidden="true" /></div>
        <div className="grid gap-3">
          {signInForm}
          {passkeyEnabled && <Button variant="outline" size="lg" className={tagged('passkey')} disabled={busy} onClick={() => void passkey()}><KeyRound aria-hidden="true" />Sign in with a passkey{lastUsedTag('passkey')}</Button>}
          {passkeyPending && <Button variant="ghost" size="lg" onClick={() => passkeyAbort.current?.abort()}>Cancel passkey sign-in</Button>}
        </div>
      </> : promotePasskey ? <>
        <div className="grid gap-3">
          <Button variant="default" size="lg" className={tagged('passkey')} disabled={busy} onClick={() => void passkey()}><KeyRound aria-hidden="true" />Sign in with a passkey{lastUsedTag('passkey')}</Button>
          {passkeyPending && <Button variant="ghost" size="lg" onClick={() => passkeyAbort.current?.abort()}>Cancel passkey sign-in</Button>}
        </div>
        <div className="grid grid-cols-[1fr_auto_1fr] items-center gap-3 text-xs text-muted-foreground"><Separator aria-hidden="true" />or sign in with password<Separator aria-hidden="true" /></div>
        <div className="grid gap-3">
          {signInForm}
        </div>
        {(config.providers.length > 0 || authority) && <>
          <div className="grid grid-cols-[1fr_auto_1fr] items-center gap-3 text-xs text-muted-foreground"><Separator aria-hidden="true" />{providerDividerLabel}<Separator aria-hidden="true" /></div>
          <div className="grid gap-3">
            {config.providers.map((provider, index) => <Button key={`${provider.kind}:${provider.id}`} variant="outline" size="lg" className={index === 0 ? tagged('sso') : undefined} disabled={busy} onClick={() => continueWithProvider(provider, config.useAnotherAccount === true)}>Continue with {provider.name}{index === 0 && lastUsedTag('sso')}</Button>)}
            {authority && <Button variant="outline" size="lg" disabled={busy} onClick={() => window.location.assign(`/auth/login?next=${encodeURIComponent(signInReturnPath())}`)}>Sign in with your authority</Button>}
          </div>
        </>}
      </> : hybridHosted && !accessDenied ? <>
        <div className="grid gap-3">
          {signInForm}
          {passkeyEnabled && <Button variant={passwordEnabled ? 'outline' : 'default'} size="lg" className={tagged('passkey')} disabled={busy} onClick={() => void passkey()}><KeyRound aria-hidden="true" />Sign in with a passkey{lastUsedTag('passkey')}</Button>}
          {passkeyPending && <Button variant="ghost" size="lg" onClick={() => passkeyAbort.current?.abort()}>Cancel passkey sign-in</Button>}
        </div>
        <div className="grid grid-cols-[1fr_auto_1fr] items-center gap-3 text-xs text-muted-foreground"><Separator aria-hidden="true" />{providerDividerLabel}<Separator aria-hidden="true" /></div>
        <div className="grid gap-3">
          {config.providers.map((provider, index) => <Button key={`${provider.kind}:${provider.id}`} variant="outline" size="lg" className={index === 0 ? tagged('sso') : undefined} disabled={busy} onClick={() => continueWithProvider(provider, config.useAnotherAccount === true)}>Continue with {provider.name}{index === 0 && lastUsedTag('sso')}</Button>)}
          {authority && <Button variant="outline" size="lg" disabled={busy} onClick={() => window.location.assign(`/auth/login?next=${encodeURIComponent(signInReturnPath())}`)}>Sign in with your authority</Button>}
        </div>
      </> : <>
        {signInForm}
        {alternatives && !accessDenied && <>
          {showForm && <div className="grid grid-cols-[1fr_auto_1fr] items-center gap-3 text-xs text-muted-foreground"><Separator aria-hidden="true" />or<Separator aria-hidden="true" /></div>}
          <div className="grid gap-3">
            {passkeyEnabled && <Button variant={passwordEnabled ? 'outline' : 'default'} size="lg" className={tagged('passkey')} disabled={busy} onClick={() => void passkey()}><KeyRound aria-hidden="true" />Sign in with a passkey{lastUsedTag('passkey')}</Button>}
            {config.providers.map((provider, index) => <Button key={`${provider.kind}:${provider.id}`} variant={!showForm && !passkeyEnabled && index === 0 ? 'default' : 'outline'} size="lg" className={index === 0 ? tagged('sso') : undefined} disabled={busy} onClick={() => continueWithProvider(provider, config.useAnotherAccount === true)}>Continue with {provider.name}{index === 0 && lastUsedTag('sso')}</Button>)}
            {authority && <Button variant="outline" size="lg" disabled={busy} onClick={() => window.location.assign(`/auth/login?next=${encodeURIComponent(signInReturnPath())}`)}>Sign in with your authority</Button>}
            {passkeyPending && <Button variant="ghost" size="lg" onClick={() => passkeyAbort.current?.abort()}>Cancel passkey sign-in</Button>}
          </div>
        </>}
      </>)}
      {config.configured && normalLogin && !accessDenied && !joining && (config.setupAvailable || config.signupAvailable) && <p className="text-center text-sm text-muted-foreground">Don’t have an account? <Button variant="link" className={`${textLink} font-medium text-foreground`} disabled={busy} onClick={() => changeScreen('setup')}>Create an account</Button></p>}
      {screen === 'setup' && !flow && !recovery && <p className="text-center text-sm text-muted-foreground">Already have an account? <Button variant="link" className={`${textLink} font-medium text-foreground`} disabled={busy} onClick={() => changeScreen('login')}>Sign in</Button></p>}
      {backToSignIn && <Button variant="ghost" size="sm" className="justify-self-center" disabled={busy}
        onClick={() => changeScreen('login')}>
        <ArrowLeft aria-hidden="true" />{flow ? 'Restart sign-in' : 'Back to sign in'}
      </Button>}
    </>}
  </section></main>;
}
