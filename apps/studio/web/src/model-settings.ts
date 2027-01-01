import { post, request } from './api';
import type { ProviderConnection, ProviderScope } from './provider-connections';

/** The jobs Settings chooses a model for. A thread's delivery runs on the Discovery model. */
export type ModelRole = 'system' | 'discovery' | 'decisions';
export type ModelDefault = { role: ModelRole; scope: ProviderScope; connectionId: string; modelId: string };
export type EffectiveModel = { provider: string; modelId: string; source: ProviderScope | 'installation' };
/** A connected provider that cannot serve Studio's agent; `category` comes from the provider library. */
export type UnusableConnection = { name: string; scope: ProviderScope; category: string };
export type ModelSettingsConnection = ProviderConnection & { usable: boolean; unusableReason?: string; unusableMessage?: string };
/** What the Decisions job offers: the platform choice, the instance connections that can serve a decision model, and the models. */
export type DecisionOptions = { platformConnectionId: string; connections: (ModelSettingsConnection & { billed?: boolean })[]; models: { id: string; name: string; libraryId: string }[] };
export type ModelSettings = { defaults: ModelDefault[]; decisions: DecisionOptions; connections: ModelSettingsConnection[]; unusable: UnusableConnection[]; canManageInstance: boolean; installationDefault: (EffectiveModel & { source: 'installation' }) | null;
  /** The server's own answer to whether an ask to Chief would be accepted; false means it is refused for want of a model. */
  chiefHasModel?: boolean;
  /** Active administrators in a shared organization who can choose Chief's model, populated for non-admins when Chief has no model. */
  administrators?: string[];
  reasoning: ReasoningSetting[]; reasoningOptions: Record<ProviderScope, ReasoningOptions>;
  /** The member's preferred coding agent; null is automatic. */
  codingAgent: CodingAgent | null;
  /** Why threads do not use that preference now; null when they do. */
  codingAgentNote?: string | null };
/** The coding agents a thread's delivery can use, by the library id of the subscription that connects each. */
export type CodingAgent = 'claude' | 'codex' | 'cursor';
export const codingAgents: { id: CodingAgent; libraryId: string; name: string }[] = [
  { id: 'claude', libraryId: 'claude-code', name: 'Claude Code' }, { id: 'codex', libraryId: 'codex', name: 'Codex' }, { id: 'cursor', libraryId: 'cursor', name: 'Cursor' }];
export type AvailableModel = { id: string; name: string; contextWindowTokens?: number };
/** How much a model reasons before it answers, in the provider index's own words. */
export type ReasoningEffort = 'none' | 'minimal' | 'low' | 'medium' | 'high' | 'xhigh' | 'max';
export type ReasoningSetting = { scope: ProviderScope; role: 'discovery'; effort: ReasoningEffort };
/** What the scope's Discovery model offers: the levels it accepts and the one it uses by itself. */
export type ReasoningOptions = { supported: ReasoningEffort[]; default: ReasoningEffort | null; adjustable: boolean };
export const reasoningLabels: Record<ReasoningEffort, string> = { none: 'Off', minimal: 'Minimal', low: 'Low', medium: 'Medium', high: 'High', xhigh: 'Extra', max: 'Max' };

export async function loadModelSettings(signal?: AbortSignal) {
  const settings = await request<ModelSettings | null>('/api/v1/models/settings', {signal});
  if (!settings || !Array.isArray(settings.defaults) || !Array.isArray(settings.connections)
      || settings.connections.some(connection => typeof connection?.usable !== 'boolean'
        || (connection.usable === false && (typeof connection.unusableReason !== 'string' || typeof connection.unusableMessage !== 'string')))
      || !Array.isArray(settings.unusable) || typeof settings.canManageInstance !== 'boolean'
      || !Array.isArray(settings.reasoning) || !(['personal', 'instance'] as const).every(scope => Array.isArray(settings.reasoningOptions?.[scope]?.supported))
      || !Array.isArray(settings.decisions?.connections) || !Array.isArray(settings.decisions?.models) || typeof settings.decisions?.platformConnectionId !== 'string'
      || !('installationDefault' in settings)
      || (settings.installationDefault !== null && (typeof settings.installationDefault?.provider !== 'string'
        || typeof settings.installationDefault?.modelId !== 'string' || settings.installationDefault?.source !== 'installation'))) {
    throw new Error('Model settings are unavailable. Refresh the page, or ask an administrator to check the installation.');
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
/** Sets the scope's Discovery reasoning; an empty effort returns to the model's own default. */
export function saveReasoning(scope: ProviderScope, effort: ReasoningEffort | '') {
  return post('/api/v1/models/reasoning', {scope,role:'discovery',effort:effort||null});
}
/** The coding agents threads can use: the member's active coding subscriptions that are in use. */
export async function loadConnectedCodingAgents(signal?: AbortSignal) {
  const { connections } = await request<{ connections: { libraryId: string; state: string; unused?: string | null }[] }>('/api/v1/providers', { signal });
  return codingAgents.filter(agent => connections.some(item => item.libraryId === agent.libraryId && item.state === 'active' && !item.unused));
}
/** Sets the coding agent threads use unless a request names another; null is automatic. */
export function saveCodingAgent(codingAgent: CodingAgent | null) {
  return post('/api/v1/models/coding-agent', { codingAgent });
}
export function loadModelCatalog(connectionId: string, signal?: AbortSignal) {
  return request<{models:AvailableModel[]}>(`/api/v1/models/catalog?connectionId=${encodeURIComponent(connectionId)}`, {signal});
}
