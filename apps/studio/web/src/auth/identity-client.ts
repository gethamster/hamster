export type LoginConfig = {
  configured: boolean;
  mode: 'off' | 'dashboard' | 'tenant';
  identityMode?: 'local' | 'hosted' | null;
  issuer?: string;
  loginToken: string;
  setupAvailable: boolean;
  signupAvailable: boolean;
  setupTokenRequired?: boolean;
  providers: { id: string; name: string; kind?: 'identity' | 'federation' }[];
  local?: { migrationRequired?: boolean };
};
export const pendingProviderConnectionKey = 'studio.pendingProviderConnection';
export class IdentityError extends Error {
  constructor(message: string, public status: number, public code?: string) { super(message); }
}
export type PasswordPolicy = { minLength: number; hasUppercase: boolean; hasLowercase: boolean; hasNumber: boolean; hasSymbol: boolean };
export async function loadPasswordPolicy(): Promise<PasswordPolicy> {
  const response = await fetch('/auth/password/policy', { credentials: 'same-origin', cache: 'no-store' });
  if (!response.ok) throw new Error('Password requirements are unavailable. Try again.');
  const policy = await response.json();
  if (!Number.isSafeInteger(policy.minLength) || policy.minLength < 1 || ['hasUppercase', 'hasLowercase', 'hasNumber', 'hasSymbol'].some(field => typeof policy[field] !== 'boolean')) throw new Error('Password requirements are unavailable. Try again.');
  return policy;
}
export function passwordRequirements(policy: PasswordPolicy): string {
  const requirements = [policy.hasUppercase ? 'an uppercase letter' : '', policy.hasLowercase ? 'a lowercase letter' : '', policy.hasNumber ? 'a number' : '', policy.hasSymbol ? 'a symbol' : ''].filter(Boolean);
  return `At least ${policy.minLength} characters${requirements.length ? `, including ${requirements.join(', ')}` : ''}.`;
}
let configuration: Promise<LoginConfig> | undefined;
export function loadConfiguration(): Promise<LoginConfig> {
  // Coalesce StrictMode mounts so simultaneous config reads cannot race the binding cookie.
  return configuration ??= (async () => {
    const response = await fetch('/auth/config', { credentials: 'same-origin', cache: 'no-store' });
    if (!response.ok) throw new Error('Could not load sign-in settings. Try again.');
    const value = await response.json();
    if (typeof value.configured !== 'boolean' || typeof value.loginToken !== 'string' || !Array.isArray(value.providers)
      || !['off', 'dashboard', 'tenant'].includes(value.mode) || typeof value.setupAvailable !== 'boolean'
      || typeof value.signupAvailable !== 'boolean'
      || value.providers.some((provider: any) => typeof provider?.id !== 'string' || typeof provider?.name !== 'string')) {
      throw new Error('This installation’s identity service needs configuration.');
    }
    return value;
  })().finally(() => { configuration = undefined; });
}
export async function send<T = Record<string, any>>(path: string, body: unknown): Promise<T> {
  const response = await fetch(path, { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  const result = await response.json().catch(() => ({}));
  if (!response.ok) throw new IdentityError(typeof result.error === 'string' ? result.error : 'The request could not be completed. Try again.', response.status, result.code);
  return result;
}
export function bindingExpired(error: unknown) {
  return error instanceof IdentityError && (error.code === 'login_expired' || error.code === 'flow_expired' || error.status === 401 || error.status === 403);
}
export function decode(value: string): ArrayBuffer {
  const raw = atob(value.replace(/-/g, '+').replace(/_/g, '/'));
  return Uint8Array.from(raw, c => c.charCodeAt(0)).buffer;
}
function encode(value: ArrayBuffer | null) {
  return value ? btoa(String.fromCharCode(...new Uint8Array(value))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '') : null;
}
export function credentialJson(credential: PublicKeyCredential) {
  const response = credential.response;
  return { id: credential.id, rawId: encode(credential.rawId), type: credential.type, response: {
    clientDataJSON: encode(response.clientDataJSON),
    ...('authenticatorData' in response ? {
      authenticatorData: encode((response as AuthenticatorAssertionResponse).authenticatorData),
      signature: encode((response as AuthenticatorAssertionResponse).signature),
      userHandle: encode((response as AuthenticatorAssertionResponse).userHandle),
    } : { attestationObject: encode((response as AuthenticatorAttestationResponse).attestationObject), transports: (response as AuthenticatorAttestationResponse).getTransports?.() }),
  }, clientExtensionResults: credential.getClientExtensionResults() };
}
export function creationOptions(value: any): PublicKeyCredentialCreationOptions {
  const options = value.publicKey || value;
  return { ...options, authenticatorSelection: { ...options.authenticatorSelection, residentKey: 'required', requireResidentKey: true }, challenge: decode(options.challenge), user: { ...options.user, id: decode(options.user.id) }, excludeCredentials: options.excludeCredentials?.map((c: any) => ({ ...c, id: decode(c.id) })) };
}
export function assertionOptions(value: any): PublicKeyCredentialRequestOptions {
  const options = value.publicKey || value;
  return { ...options, challenge: decode(options.challenge), allowCredentials: options.allowCredentials?.map((c: any) => ({ ...c, id: decode(c.id) })) };
}
export function expiry(expiresIn?: number) { return Date.now() + Math.min(Math.max(expiresIn || 300, 1), 300) * 1000; }

// Discovery identifies an account; only the subsequent provider assertion authenticates it.
export async function discoverPasskey(signal: AbortSignal, mediation: CredentialMediationRequirement = 'optional'): Promise<string> {
  if (!window.PublicKeyCredential || !navigator.credentials) throw new Error('Passkeys are unavailable in this browser. Use your password or another sign-in option.');
  const credential = await navigator.credentials.get({
    publicKey: { challenge: crypto.getRandomValues(new Uint8Array(32)), rpId: window.location.hostname, allowCredentials: [], userVerification: 'required', timeout: 300_000 },
    mediation, signal,
  }) as PublicKeyCredential | null;
  const handle = (credential?.response as AuthenticatorAssertionResponse | undefined)?.userHandle;
  if (!handle) throw new Error('This passkey cannot identify your account. Enter your email to use it, or choose another sign-in option.');
  const userId = new TextDecoder('utf-8', { fatal: true }).decode(handle);
  if (!/^[a-zA-Z0-9_-]{1,200}$/.test(userId)) throw new Error('This passkey cannot identify your account.');
  return userId;
}
