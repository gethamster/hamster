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
export function chiefHasNoModel(settings) {
  if (!settings || chiefModelChosen(settings)) return false
  if (settings.installationDefault == null) return true
  return !settings.connections.some(usableModelConnection)
    && settings.defaults.some(item => item.scope === 'instance' && item.role === 'system')
}

/** An administrator can fix a missing Chief model, so the first sign-in asks them to. */
export function needsModelChoice(settings) {
  return !!settings?.canManageInstance && chiefHasNoModel(settings)
}

/** True when the instance names a model for Chief on a usable connection. */
export function chiefModelChosen(settings) {
  if (!settings) return false
  return settings.defaults.some(item => item.scope === 'instance' && (item.role === 'system' || item.role === 'discovery')
    && settings.connections.some(connection => connection.id === item.connectionId && usableModelConnection(connection)))
}

export const LATER = 'To add a model later, open Settings → Inference under Instance, connect one on Connections, then choose Chief’s model on Models.'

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
