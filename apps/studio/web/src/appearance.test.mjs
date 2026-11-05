import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import vm from 'node:vm'
import { APPEARANCE_KEY, APPEARANCE_EVENT, readAppearance, setAppearance, initializeAppearance } from './appearance.mjs'

function environment(saved, dark = false) {
  const listeners = new Map()
  const values = new Map(saved ? [[APPEARANCE_KEY, saved]] : [])
  const query = { matches: dark, addEventListener: (_, fn) => listeners.set('media', fn), removeEventListener: () => listeners.delete('media') }
  const window = {
    localStorage: { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) },
    matchMedia: () => query,
    CustomEvent: class { constructor(type, init) { this.type = type; this.detail = init.detail } },
    addEventListener: (type, fn) => listeners.set(type, fn),
    removeEventListener: type => listeners.delete(type),
    dispatchEvent: event => listeners.get(event.type)?.(event),
  }
  const classes = new Set()
  const document = { documentElement: { classList: { toggle: (name, enabled) => enabled ? classes.add(name) : classes.delete(name) }, style: {} }, querySelectorAll: () => [] }
  return { window, document, query, classes, listeners }
}

test('defaults to system and follows live OS changes', () => {
  const env = environment(undefined, true)
  const cleanup = initializeAppearance(env.window, env.document)
  assert.equal(readAppearance(env.window.localStorage), 'system')
  assert.ok(env.classes.has('dark'))
  env.query.matches = false
  env.listeners.get('media')()
  assert.equal(env.classes.has('dark'), false)
  cleanup()
  assert.equal(env.listeners.size, 0)
})

test('explicit modes persist and override OS preference until system is selected', () => {
  const env = environment('light', true)
  initializeAppearance(env.window, env.document)
  assert.equal(env.classes.has('dark'), false)
  assert.equal(setAppearance('dark', env.window, env.document), true)
  assert.equal(readAppearance(env.window.localStorage), 'dark')
  assert.equal(env.document.documentElement.style.colorScheme, 'dark')
  env.query.matches = false
  env.listeners.get('media')()
  assert.ok(env.classes.has('dark'))
  setAppearance('system', env.window, env.document)
  assert.equal(env.classes.has('dark'), false)
})

test('storage changes synchronize tabs and clearing preference returns to system', () => {
  const env = environment('light', true)
  initializeAppearance(env.window, env.document)
  env.listeners.get('storage')({ key: APPEARANCE_KEY, newValue: 'dark' })
  assert.ok(env.classes.has('dark'))
  env.query.matches = false
  env.listeners.get('storage')({ key: null, newValue: null })
  assert.equal(env.classes.has('dark'), false)
})

test('unavailable storage still applies selection and notifies subscribers', () => {
  const env = environment(undefined, true)
  Object.defineProperty(env.window, 'localStorage', { get() { throw new Error('unavailable') } })
  initializeAppearance(env.window, env.document)
  assert.equal(setAppearance('light', env.window, env.document), false)
  assert.equal(env.classes.has('dark'), false)
  env.listeners.get('media')()
  assert.equal(env.classes.has('dark'), false)
  assert.equal(readAppearance(undefined), 'system')
})

test('invalid stored values fall back to system and invalid selections are rejected', () => {
  const env = environment('invalid')
  assert.equal(readAppearance(env.window.localStorage), 'system')
  assert.throws(() => setAppearance('invalid', env.window, env.document), /appearance/i)
  assert.equal(typeof APPEARANCE_EVENT, 'string')
})

test('storage write failures report unsuccessful persistence while applying appearance', () => {
  const env = environment('system', false)
  env.window.localStorage.setItem = () => { throw new Error('quota exceeded') }
  initializeAppearance(env.window, env.document)
  assert.equal(setAppearance('dark', env.window, env.document), false)
  assert.ok(env.classes.has('dark'))
})

test('theme-color tags follow the applied theme, including a forced one', () => {
  const env = environment('dark', false)
  const metas = [{ media: '(prefers-color-scheme: light)', content: '#fafaf9' }, { media: '(prefers-color-scheme: dark)', content: '#141414' }]
  env.document.querySelectorAll = selector => selector === 'meta[name="theme-color"]' ? metas : []
  initializeAppearance(env.window, env.document)
  assert.deepEqual(metas.map(meta => meta.content), ['#141414', '#141414'])
  setAppearance('light', env.window, env.document)
  assert.deepEqual(metas.map(meta => meta.content), ['#fafaf9', '#fafaf9'])
  env.query.matches = true
  setAppearance('system', env.window, env.document)
  assert.deepEqual(metas.map(meta => meta.content), ['#141414', '#141414'])
})

test('the first-paint boot script applies the same key, modes and theme colors as appearance.mjs', () => {
  const boot = readFileSync(new URL('../public/appearance-boot.js', import.meta.url), 'utf8')
  const paint = (saved, dark, storage, run) => {
    const env = environment(saved, dark)
    if (!storage) Object.defineProperty(env.window, 'localStorage', { get() { throw new Error('unavailable') } })
    const metas = [{ content: '#fafaf9' }, { content: '#141414' }]
    env.document.querySelectorAll = selector => selector === 'meta[name="theme-color"]' ? metas : []
    run(env)
    return { dark: env.classes.has('dark'), colorScheme: env.document.documentElement.style.colorScheme, metas: metas.map(meta => meta.content) }
  }
  for (const saved of [undefined, 'system', 'light', 'dark', 'invalid']) for (const dark of [false, true]) for (const storage of [true, false]) {
    const runtime = paint(saved, dark, storage, env => initializeAppearance(env.window, env.document))
    const booted = paint(saved, dark, storage, env => vm.runInNewContext(boot, Object.defineProperties({ document: env.document }, {
      localStorage: { get: () => env.window.localStorage }, matchMedia: { value: env.window.matchMedia },
    })))
    assert.deepEqual(booted, runtime, `saved ${saved}, OS dark ${dark}, storage ${storage}`)
  }
})
