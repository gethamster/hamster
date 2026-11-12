import { post, request } from './api';
import type { ProviderConnection, ProviderScope } from './provider-connections';

export type ModelRole = 'system' | 'discovery' | 'delivery';
export type ModelDefault = { role: ModelRole; scope: ProviderScope; connectionId: string; modelId: string };
export type EffectiveModel = { provider: string; modelId: string; source: ProviderScope | 'installation' };
/** A connected provider that cannot serve Studio's agent; `category` comes from the provider library. */
export type UnusableConnection = { name: string; scope: ProviderScope; category: string };
export type ModelSettingsConnection = ProviderConnection & { usable: boolean; unusableReason?: string; unusableMessage?: string };
export type ModelSettings = { defaults: ModelDefault[]; connections: ModelSettingsConnection[]; unusable: UnusableConnection[]; canManageInstance: boolean; installationDefault: (EffectiveModel & { source: 'installation' }) | null };
export type AvailableModel = { id: string; name: string; contextWindowTokens?: number };

export async function loadModelSettings(signal?: AbortSignal) {
  const settings = await request<ModelSettings | null>('/api/v1/models/settings', {signal});
  if (!settings || !Array.isArray(settings.defaults) || !Array.isArray(settings.connections)
      || settings.connections.some(connection => typeof connection?.usable !== 'boolean'
        || (connection.usable === false && (typeof connection.unusableReason !== 'string' || typeof connection.unusableMessage !== 'string')))
      || !Array.isArray(settings.unusable) || typeof settings.canManageInstance !== 'boolean'
      || !('installationDefault' in settings)
      || (settings.installationDefault !== null && (typeof settings.installationDefault?.provider !== 'string'
        || typeof settings.installationDefault?.modelId !== 'string' || settings.installationDefault?.source !== 'installation'))) {
    throw new Error('Model settings are unavailable. Update the Studio server and reload.');
  }
  return settings;
}

export function effectiveModel(settings: ModelSettings, scope: ProviderScope, role: ModelRole): EffectiveModel | null {
  const scopes: ProviderScope[] = scope === 'personal' ? ['personal', 'instance'] : ['instance'];
  for (const source of scopes) {
    const selected = settings.defaults.find(item => item.scope === source && item.role === role)
      ?? settings.defaults.find(item => item.scope === source && item.role === 'system');
    if (selected) {
      const connection = settings.connections.find(item => item.id === selected.connectionId);
      return { provider: connection?.name ?? 'Unavailable provider', modelId: selected.modelId, source };
    }
  }
  return settings.installationDefault;
}
export function saveModelDefault(scope: ProviderScope, role: ModelRole, connectionId: string, modelId: string) {
  return post('/api/v1/models/settings', {scope,role,connectionId:connectionId||null,modelId:connectionId?modelId:null});
}
export function loadModelCatalog(connectionId: string, signal?: AbortSignal) {
  return request<{models:AvailableModel[]}>(`/api/v1/models/catalog?connectionId=${encodeURIComponent(connectionId)}`, {signal});
}
