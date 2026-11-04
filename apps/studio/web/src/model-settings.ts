import { post, request } from './api';
import type { ProviderConnection, ProviderScope } from './provider-connections';

export type ModelRole = 'system' | 'discovery' | 'delivery';
export type ModelDefault = { role: ModelRole; scope: ProviderScope; connectionId: string; modelId: string };
/** A connected provider that cannot serve Studio's agent; `category` comes from the provider library. */
export type UnusableConnection = { name: string; scope: ProviderScope; category: string };
export type ModelSettings = { defaults: ModelDefault[]; connections: ProviderConnection[]; unusable: UnusableConnection[]; canManageInstance: boolean };
export type AvailableModel = { id: string; name: string; contextWindowTokens?: number };

export function loadModelSettings(signal?: AbortSignal) {
  return request<ModelSettings>('/api/v1/models/settings', {signal});
}
export function saveModelDefault(scope: ProviderScope, role: ModelRole, connectionId: string, modelId: string) {
  return post('/api/v1/models/settings', {scope,role,connectionId:connectionId||null,modelId:connectionId?modelId:null});
}
export function loadModelCatalog(connectionId: string, signal?: AbortSignal) {
  return request<{models:AvailableModel[]}>(`/api/v1/models/catalog?connectionId=${encodeURIComponent(connectionId)}`, {signal});
}
