// Applies the saved appearance before first paint, so a dark theme doesn't flash light.
// A classic same-origin file: /agent-consent's CSP (script-src 'self') blocks inline scripts.
// appearance.mjs stays the runtime owner; appearance.test.mjs keeps the two in sync.
{
  let mode = 'system'
  try { mode = localStorage.getItem('studio.appearance') } catch { /* Unavailable storage means system. */ }
  const dark = mode === 'dark' || (mode !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches)
  document.documentElement.classList.toggle('dark', dark)
  document.documentElement.style.colorScheme = dark ? 'dark' : 'light'
  for (const meta of document.querySelectorAll('meta[name="theme-color"]')) meta.content = dark ? '#141414' : '#fafaf9'
}
