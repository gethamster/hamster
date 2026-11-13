export const APPEARANCE_KEY = 'studio.appearance'
export const APPEARANCE_EVENT = 'studio:appearance'
const modes = ['system', 'light', 'dark']
const normalize = value => modes.includes(value) ? value : 'system'

export function readAppearance(storage) {
  try { return normalize(storage?.getItem(APPEARANCE_KEY)) } catch { return 'system' }
}

export function storageFor(window) {
  try { return window.localStorage } catch { return undefined }
}

// The canvas colours, as in index.html's theme-color tags. public/appearance-boot.js applies
// this same theme before first paint; appearance.test.mjs keeps the two in sync.
const themeColors = { light: '#fafaf9', dark: '#141414' }

function applyAppearance(mode, window, document) {
  const dark = mode === 'dark' || (mode === 'system' && window.matchMedia('(prefers-color-scheme: dark)').matches)
  document.documentElement.classList.toggle('dark', dark)
  document.documentElement.style.colorScheme = dark ? 'dark' : 'light'
  for (const meta of document.querySelectorAll('meta[name="theme-color"]')) meta.content = themeColors[dark ? 'dark' : 'light']
}

export function setAppearance(mode, window, document) {
  if (!modes.includes(mode)) throw new Error('Unknown appearance mode')
  let saved = false
  try {
    const storage = storageFor(window)
    if (storage) { storage.setItem(APPEARANCE_KEY, mode); saved = true }
  } catch { /* The return value lets callers report unavailable persistence. */ }
  applyAppearance(mode, window, document)
  window.dispatchEvent(new window.CustomEvent(APPEARANCE_EVENT, { detail: mode }))
  return saved
}

export function initializeAppearance(window, document) {
  let mode = readAppearance(storageFor(window))
  const media = window.matchMedia('(prefers-color-scheme: dark)')
  const apply = () => applyAppearance(mode, window, document)
  const onSelection = event => { mode = normalize(event.detail); apply() }
  const onStorage = event => {
    if (event.key !== APPEARANCE_KEY && event.key !== null) return
    mode = normalize(event.newValue)
    apply()
    window.dispatchEvent(new window.CustomEvent(APPEARANCE_EVENT, { detail: mode }))
  }
  apply()
  media.addEventListener('change', apply)
  window.addEventListener(APPEARANCE_EVENT, onSelection)
  window.addEventListener('storage', onStorage)
  return () => {
    media.removeEventListener('change', apply)
    window.removeEventListener(APPEARANCE_EVENT, onSelection)
    window.removeEventListener('storage', onStorage)
  }
}
