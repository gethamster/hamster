import { post, request } from './api';
import type { ProviderConnection, ProviderScope } from './provider-connections';

export type ModelRole = 'system' | 'discovery' | 'delivery';
export type ModelDefault = { role: ModelRole; scope: ProviderScope; connectionId: string; modelId: string };
/** A connected provider that cannot serve Studio's agent; `category` comes from the provider library. */
export type UnusableConnection = { name: string; scope: ProviderScope; category: string };
export type ModelSettings = { defaults: ModelDefault[]; connections: ProviderConnection[]; unusable: UnusableConnection[]; canManageInstance: boolean };
export type AvailableModel = { id: string; name: string; contextWindowTokens?: number };

export async function loadModelSettings(signal?: AbortSignal) {
  const settings = await request<ModelSettings | null>('/api/v1/models/settings', {signal});
  if (!settings || !Array.isArray(settings.defaults) || !Array.isArray(settings.connections)
      || !Array.isArray(settings.unusable) || typeof settings.canManageInstance !== 'boolean') {
    throw new Error('Model settings are unavailable. Update the Studio server and reload.');
  }
  return settings;
}
export function saveModelDefault(scope: ProviderScope, role: ModelRole, connectionId: string, modelId: string) {
  return post('/api/v1/models/settings', {scope,role,connectionId:connectionId||null,modelId:connectionId?modelId:null});
}
export function loadModelCatalog(connectionId: string, signal?: AbortSignal) {
  return request<{models:AvailableModel[]}>(`/api/v1/models/catalog?connectionId=${encodeURIComponent(connectionId)}`, {signal});
}
