// When Studio asks an administrator to choose Chief's model after the first sign-in.

/** A connected model provider Chief can use now. */
export function usableModelConnection(connection) {
  return connection.state === 'active' && connection.selected && connection.usable !== false
    && (connection.capability ?? 'inference') === 'inference'
}

/**
 * Chief has no model yet: no installation default and no Chief model chosen, even when a
 * provider is already connected; or no usable connection and a saved instance Default
 * whose provider is unavailable.
 */
export function needsModelChoice(settings) {
  if (!settings?.canManageInstance || chiefModelChosen(settings)) return false
  if (settings.installationDefault == null) return true
  return !settings.connections.some(usableModelConnection)
    && settings.defaults.some(item => item.scope === 'instance' && item.role === 'system')
}

/** True when the instance names a model for Chief on a usable connection. */
export function chiefModelChosen(settings) {
  if (!settings) return false
  return settings.defaults.some(item => item.scope === 'instance' && (item.role === 'system' || item.role === 'discovery')
    && settings.connections.some(connection => connection.id === item.connectionId && usableModelConnection(connection)))
}

export const LATER = 'To add a model later, open Settings → Inference under Instance, connect one on Connections, then choose Chief’s model on Models.'

/** Plain-language notice when Chief has no model, naming administrators for non-admins when known. */
export function noModelNoticeMessage(role, administrators = []) {
  if (role === 'admin') return 'Chief has no model yet.'
  const names = Array.isArray(administrators)
    ? administrators.map(name => typeof name === 'string' ? name.trim() : '').filter(Boolean)
    : []
  if (names.length === 0) return 'Chief has no model yet. Ask an administrator to choose one.'
  if (names.length === 1) return `Chief has no model yet. Ask ${names[0]} to choose one.`
  if (names.length === 2) return `Chief has no model yet. Ask ${names[0]} or ${names[1]} to choose one.`
  if (names.length === 3) return `Chief has no model yet. Ask ${names[0]}, ${names[1]}, or ${names[2]} to choose one.`
  return `Chief has no model yet. Ask ${names[0]}, ${names[1]}, or another administrator to choose one.`
}

function storage(scope) {
  try { return scope.localStorage } catch { return undefined }
}
const key = userId => `hamster:first-model-skipped:${userId}`

export function skippedModelChoice(userId, scope = globalThis) {
  try { return storage(scope)?.getItem(key(userId)) === '1' } catch { return false }
}
export function skipModelChoice(userId, scope = globalThis) {
  try { storage(scope)?.setItem(key(userId), '1') } catch { /* the choice is asked again next time */ }
}
