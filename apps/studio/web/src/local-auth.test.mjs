import test from 'node:test'
import assert from 'node:assert/strict'
import { localAccountUpdate, localCredentials, localSetup, loginConfiguration } from './auth/local-auth.mjs'

const form = values => {
  const value = new FormData()
  for (const [key, entry] of Object.entries(values)) value.set(key, entry)
  return value
}
const credentials = { username: 'Local.Owner', password: '  twelve characters  ' }

test('a standalone installation has no invented Google or Hamster choice', () => {
  assert.deepEqual(loginConfiguration({ mode: 'off', providers: [], local: { enabled: true, setupRequired: true } }), {
    mode: 'off', providers: [], local: { enabled: true, setupRequired: true, singleAccount: false },
  })
  assert.equal(loginConfiguration({ mode: 'off', providers: [] }).local.enabled, false)
  assert.throws(() => loginConfiguration({ mode: 'off' }), /sign-in settings/)
})

test('configured external providers remain optional choices alongside local sign-in', () => {
  const value = loginConfiguration({ mode: 'off', providers: [{ id: 'hamster', name: 'Hamster' }], local: { enabled: true } })
  assert.deepEqual(value.providers, [{ id: 'hamster', name: 'Hamster' }])
  assert.equal(value.local.enabled, true)
  assert.equal(value.local.setupRequired, false)
})

test('credential payload normalizes the username and preserves the exact password', () => {
  assert.deepEqual(localCredentials(form({ ...credentials, username: '  Local.Owner  ', setupToken: 'not-for-login' })), {
    username: 'local.owner', password: credentials.password,
  })
  for (const username of ['ab', '-owner', 'has space', 'a'.repeat(65)]) assert.throws(() => localCredentials(form({ ...credentials, username })), /username/)
  for (const password of ['short', 'a'.repeat(1025)]) assert.throws(() => localCredentials(form({ ...credentials, password })), /password/)
})

test('first setup includes only the local enrollment code and named account', () => {
  assert.deepEqual(localSetup(form({ ...credentials, name: ' Owner ', setupToken: ' local-code ', currentPassword: 'irrelevant' })), {
    username: 'local.owner', password: credentials.password, name: 'Owner', setupToken: 'local-code',
  })
  assert.throws(() => localSetup(form({ ...credentials, name: 'Owner' })), /setup code/)
  assert.throws(() => localSetup(form({ ...credentials, setupToken: 'code', name: ' ' })), /name/)
})

test('only existing local credentials require current-password confirmation', () => {
  assert.deepEqual(localAccountUpdate(form({ ...credentials, currentPassword: 'ignore-on-enrollment' }), false), {
    password: credentials.password,
  })
  assert.throws(() => localAccountUpdate(form(credentials), true), /current local password/)
  assert.equal(localAccountUpdate(form({ ...credentials, currentPassword: ' exact old value ' }), true).currentPassword, ' exact old value ')
})

test('password attachment never submits username, email or identity edits', () => {
  assert.deepEqual(localAccountUpdate(form({ password: credentials.password, username: 'changed', email: 'changed@example.invalid' }), false), { password: credentials.password })
})

test('a single existing local account supports password-only sign-in', () => {
 assert.equal(loginConfiguration({mode:'off',providers:[],local:{enabled:true,singleAccount:true}}).local.singleAccount,true)
})
