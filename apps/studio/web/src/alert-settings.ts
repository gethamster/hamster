import { request } from './api';

/** The names Signals accepts for a service or an environment. An unescaped hyphen makes browsers ignore the pattern. */
export const signalName = {
  maxLength: 128,
  pattern: '[A-Za-z0-9][A-Za-z0-9._:\\-]*',
  title: 'Start with a letter or number. After that, use letters, numbers, dots, dashes, colons and underscores, with no spaces.',
};

export type AlertInput = {
  name: string;
  projectId: string;
  agentId?: string | null;
  destinationId?: string | null;
  environment: string;
  service: string;
  kind: 'log_count' | 'http_status_count';
  message?: string;
  statusCode?: number;
  threshold: number;
  windowSeconds: number;
  durationSeconds: number;
  enabled: boolean;
};
export type AlertRule = AlertInput & {
  id: string;
  lastEvaluatedAt: string | null;
  lastValue: number | null;
  lastDeliveryAt: string | null;
  lastDeliveryError: string | null;
  deliveryPending: boolean;
};
export type AlertSettings = {
  items: AlertRule[];
  agents: { id: string; label: string; projectIds: string[]; webhookHost: string }[];
  /** `platform`: rules in this project count the platform's own records only. */
  projects: { id: string; orgId: string; name: string; platform?: boolean }[];
  destinations: AlertDestination[];
};
const base = '/api/v1/alerts';
export const loadAlerts = (signal?: AbortSignal) => request<AlertSettings>(base, { signal });
export const saveAlert = (input: AlertInput, id?: string, operationId?: string) => request<AlertRule>(id ? `${base}/${encodeURIComponent(id)}` : base, {
  method: id ? 'PUT' : 'POST', body: JSON.stringify({ ...input, ...(!id ? { operationId } : {}) }),
});
export const removeAlert = (id: string) => request<void>(`${base}/${encodeURIComponent(id)}`, { method: 'DELETE' });

export type AlertDestination = { id: string; name: string; host: string; authConfigured: boolean; headerNames?: string[]; hasBodyTemplate?: boolean };
export type DestinationInput = { name: string; url: string; headers: Record<string, string>; bodyTemplate?: unknown; signingSecret?: string };
export const saveDestination = (input: DestinationInput, id: string, replacing = false) => request<AlertDestination>(replacing ? `/api/v1/alert-destinations/${encodeURIComponent(id)}` : '/api/v1/alert-destinations', {
  method: replacing ? 'PUT' : 'POST', body: JSON.stringify({ ...input, id }),
});
export const testDestination = (id: string) => request<unknown>(`/api/v1/alert-destinations/${encodeURIComponent(id)}/test`, { method: 'POST' });
export const removeDestination = (id: string) => request<void>(`/api/v1/alert-destinations/${encodeURIComponent(id)}`, { method: 'DELETE' });
