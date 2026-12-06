import { test } from 'node:test'
import assert from 'node:assert/strict'
import { chiefModelChosen, needsModelChoice, noModelNoticeMessage, skipModelChoice, skippedModelChoice } from './first-model.mjs'

const connection = (overrides = {}) => ({ id: 'c1', state: 'active', selected: true, usable: true, scope: 'instance', ...overrides })
const settings = (overrides = {}) => ({
  canManageInstance: true, connections: [], defaults: [], installationDefault: null, ...overrides,
})
const installationDefault = { provider: 'vertex', modelId: 'gemini-4-argon', source: 'installation' }

test('an administrator without a usable model is asked to choose one', () => {
  assert.equal(needsModelChoice(settings()), true)
  assert.equal(needsModelChoice(settings({ connections: [connection({ usable: false })] })), true)
  assert.equal(needsModelChoice(settings({ connections: [connection({ capability: 'build' })] })), true)
})

test('a connected provider without a chosen Chief model still asks, so a reload keeps the step', () => {
  assert.equal(needsModelChoice(settings({ connections: [connection()] })), true)
  const chosen = [{ scope: 'instance', role: 'system', connectionId: 'c1', modelId: 'm' }]
  assert.equal(needsModelChoice(settings({ connections: [connection()], defaults: chosen })), false)
  assert.equal(needsModelChoice(settings({ connections: [connection()], installationDefault })), false)
})

test('members and missing settings are never asked', () => {
  assert.equal(needsModelChoice(settings({ canManageInstance: false })), false)
  assert.equal(needsModelChoice(undefined), false)
})

test('an installation default skips model choice without a provider connection', () => {
  assert.equal(needsModelChoice(settings({ installationDefault })), false)
})

test('a stale instance Default blocks the installation fallback', () => {
  const defaults = [{ scope: 'instance', role: 'system', connectionId: 'revoked', modelId: 'm' }]
  assert.equal(needsModelChoice(settings({ defaults, installationDefault })), true)
})

test('a stale instance Discovery choice alone allows the installation fallback', () => {
  const defaults = [{ scope: 'instance', role: 'discovery', connectionId: 'revoked', modelId: 'm' }]
  assert.equal(needsModelChoice(settings({ defaults, installationDefault })), false)
})

test('Chief has a model once the instance names one on a usable connection', () => {
  assert.equal(chiefModelChosen(settings({ connections: [connection()] })), false)
  assert.equal(chiefModelChosen(settings({ connections: [connection()], defaults: [{ scope: 'instance', role: 'system', connectionId: 'c1', modelId: 'm' }] })), true)
  assert.equal(chiefModelChosen(settings({ connections: [connection({ usable: false })], defaults: [{ scope: 'instance', role: 'discovery', connectionId: 'c1', modelId: 'm' }] })), false)
  assert.equal(chiefModelChosen(settings({ connections: [connection()], defaults: [{ scope: 'personal', role: 'system', connectionId: 'c1', modelId: 'm' }] })), false)
})

test('skipping is remembered per member and survives missing storage', () => {
  const values = new Map()
  const scope = { localStorage: { getItem: k => values.get(k) ?? null, setItem: (k, v) => values.set(k, v) } }
  assert.equal(skippedModelChoice('u1', scope), false)
  skipModelChoice('u1', scope)
  assert.equal(skippedModelChoice('u1', scope), true)
  assert.equal(skippedModelChoice('u2', scope), false)
  const broken = { get localStorage() { throw new Error('blocked') } }
  skipModelChoice('u1', broken)
  assert.equal(skippedModelChoice('u1', broken), false)
})

test('no-model notice names administrators for non-admins when available', () => {
  assert.equal(noModelNoticeMessage('admin', ['Alice']), 'Chief has no model yet.')
  assert.equal(noModelNoticeMessage('member', []), 'Chief has no model yet. Ask an administrator to choose one.')
  assert.equal(noModelNoticeMessage('member', ['Alice']), 'Chief has no model yet. Ask Alice to choose one.')
  assert.equal(noModelNoticeMessage('member', ['Alice', 'Bob']), 'Chief has no model yet. Ask Alice or Bob to choose one.')
  assert.equal(noModelNoticeMessage('member', ['Alice', 'Bob', 'Carol']), 'Chief has no model yet. Ask Alice, Bob, or Carol to choose one.')
  assert.equal(noModelNoticeMessage('member', ['Alice', 'Bob', 'Carol', 'Dan']), 'Chief has no model yet. Ask Alice, Bob, or another administrator to choose one.')
})
