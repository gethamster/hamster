import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
const source = await readFile(new URL('./auth/identity-client.ts', import.meta.url), 'utf8');
const javascript = stripTypeScriptTypes(source, { mode: 'transform' });
const client = await import(`data:text/javascript;base64,${Buffer.from(javascript).toString('base64')}`);

test('dedicated identity configuration preserves independent and federation choices', async () => {
  const original = globalThis.fetch;
  const value = { configured: true, mode: 'off', identityMode: 'local', loginToken: 'binding', setupAvailable: true, signupAvailable: true, providers: [] };
  try {
    globalThis.fetch = async (path, options) => { assert.equal(path, '/auth/config'); assert.equal(options.cache, 'no-store'); return Response.json(value); };
    assert.deepEqual(await client.loadConfiguration(), value);
    value.mode = 'dashboard'; value.providers = [{ id: 'authority', name: 'Authority', kind: 'federation' }];
    assert.deepEqual((await client.loadConfiguration()).providers, value.providers);
    globalThis.fetch = async () => Response.json({ mode: 'off', providers: [], local: { enabled: true } });
    await assert.rejects(client.loadConfiguration(), /identity service needs configuration/);
  } finally { globalThis.fetch = original; }
});
test('failed credentials are submitted exactly once and expiry remains explicit', async () => {
  const original = globalThis.fetch; let attempts = 0;
  try {
    const body = { loginName: 'Owner@example.test', password: ' exact password ', loginToken: 'binding' };
    globalThis.fetch = async (path, options) => {
      attempts++; assert.equal(path, '/auth/password'); assert.equal(options.credentials, 'same-origin');
      assert.deepEqual(JSON.parse(options.body), body);
      return Response.json({ error: 'Expired.', code: 'login_expired' }, { status: 403 });
    };
    await assert.rejects(client.send('/auth/password', body), error => client.bindingExpired(error));
    assert.equal(attempts, 1);
    assert.equal(client.bindingExpired(new client.IdentityError('Wrong code.', 400)), false);
  } finally { globalThis.fetch = original; }
});
test('WebAuthn converts binary fields without losing credential bindings', () => {
  const options = client.creationOptions({ challenge: 'AQID', user: { id: 'BAU', name: 'owner' }, excludeCredentials: [{ id: 'Bgc', type: 'public-key' }] });
  assert.deepEqual([...new Uint8Array(options.challenge)], [1, 2, 3]);
  assert.equal(options.authenticatorSelection.residentKey, 'required');
  assert.equal(options.authenticatorSelection.requireResidentKey, true);
  assert.deepEqual([...new Uint8Array(options.user.id)], [4, 5]);
  assert.deepEqual([...new Uint8Array(options.excludeCredentials[0].id)], [6, 7]);
  const assertion = client.assertionOptions({ publicKey: { challenge: 'AQID', allowCredentials: [{ id: 'Bgc', type: 'public-key' }] } });
  assert.deepEqual([...new Uint8Array(assertion.allowCredentials[0].id)], [6, 7]);
  const buffer = bytes => new Uint8Array(bytes).buffer;
  const credential = client.credentialJson({ id: 'key', rawId: buffer([1, 2]), type: 'public-key', response: { clientDataJSON: buffer([3]), authenticatorData: buffer([4]), signature: buffer([5]), userHandle: null }, getClientExtensionResults: () => ({}) });
  assert.deepEqual(credential, { id: 'key', rawId: 'AQI', type: 'public-key', response: { clientDataJSON: 'Aw', authenticatorData: 'BA', signature: 'BQ', userHandle: null }, clientExtensionResults: {} });
});
test('challenge expiry never exceeds the server binding window', () => {
  const now = Date.now();
  assert.ok(client.expiry(3600) <= now + 300_001);
  assert.ok(client.expiry(1) >= now + 1000);
});
test('signup exposes the actual provider password policy and rejects malformed policy', async () => {
  const original = globalThis.fetch;
  const policy = { minLength: 8, hasUppercase: true, hasLowercase: true, hasNumber: true, hasSymbol: true };
  try {
    globalThis.fetch = async path => { assert.equal(path, '/auth/password/policy'); return Response.json(policy); };
    assert.deepEqual(await client.loadPasswordPolicy(), policy);
    assert.equal(client.passwordRequirements(policy), 'At least 8 characters, including an uppercase letter, a lowercase letter, a number, a symbol.');
    globalThis.fetch = async () => Response.json({ minLength: 8 });
    await assert.rejects(client.loadPasswordPolicy(), /Password requirements are unavailable/);
  } finally { globalThis.fetch = original; }
});

test('passkey discovery offers every account and returns only an untrusted account selector', async () => {
  const previousWindow = globalThis.window;
  const credentials = Object.getOwnPropertyDescriptor(navigator, 'credentials');
  const controller = new AbortController();
  let calls = 0;
  try {
    globalThis.window = { PublicKeyCredential: {}, location: { hostname: 'studio.example.test' } };
    Object.defineProperty(navigator, 'credentials', { configurable: true, value: { get: async options => {
      calls++;
      assert.equal(options.mediation, 'conditional');
      assert.equal(options.signal, controller.signal);
      assert.equal(options.publicKey.rpId, 'studio.example.test');
      assert.equal(options.publicKey.userVerification, 'required');
      assert.deepEqual(options.publicKey.allowCredentials, []);
      assert.equal(options.publicKey.challenge.byteLength, 32);
      return { response: { userHandle: new TextEncoder().encode('123456').buffer } };
    } } });
    assert.equal(await client.discoverPasskey(controller.signal, 'conditional'), '123456');
    assert.equal(calls, 1);
    navigator.credentials.get = async () => ({ response: { userHandle: null } });
    await assert.rejects(client.discoverPasskey(controller.signal), /cannot identify your account/);
    navigator.credentials.get = async () => ({ response: { userHandle: new TextEncoder().encode('../user').buffer } });
    await assert.rejects(client.discoverPasskey(controller.signal), /cannot identify your account/);
  } finally {
    if (previousWindow === undefined) delete globalThis.window; else globalThis.window = previousWindow;
    if (credentials) Object.defineProperty(navigator, 'credentials', credentials); else delete navigator.credentials;
  }
});
