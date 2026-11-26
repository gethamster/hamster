import { request } from './api';

export type VariableConsumer = 'delivery' | 'build' | 'publication' | 'deployment';
export type ProjectVariable = {
  id: string;
  name: string;
  environment: string;
  kind: 'variable' | 'secret';
  value?: string;
  consumers: VariableConsumer[];
  revision: number;
};
export type VariableInput = Pick<ProjectVariable, 'name' | 'environment' | 'consumers'> & {
  value: string;
  expectedRevision?: number;
};
export type DeliveryVariableEnvironment = { name: string; revision: number };
export type PreviewLinks = { enabled: boolean; offered: boolean; sizePage?: string | null };
const path = (org: string, project: string) => `/api/v1/admin/organizations/${org}/projects/${project}/variables`;
export const loadVariables = (org: string, project: string, signal?: AbortSignal) =>
  request<{ projectId: string; buildSecretsAvailable?: boolean; variables: ProjectVariable[]; deliveryEnvironment: DeliveryVariableEnvironment; previewLinks?: PreviewLinks }>(path(org, project), { signal });
export const saveVariable = (org: string, project: string, input: VariableInput) =>
  request<ProjectVariable>(path(org, project), { method: 'POST', body: JSON.stringify(input) });
export const deleteVariable = (org: string, project: string, variable: ProjectVariable) =>
  request<void>(`${path(org, project)}/${variable.id}?revision=${variable.revision}`, { method: 'DELETE' });

export const saveDeliveryVariableEnvironment = (org: string, project: string, name: string, expectedRevision: number) =>
  request<DeliveryVariableEnvironment>(`${path(org, project)}/delivery-environment`, { method: 'PUT', body: JSON.stringify({ name, expectedRevision }) });

export const savePreviewLinks = (org: string, project: string, enabled: boolean) =>
  request<PreviewLinks>(`/api/v1/admin/organizations/${org}/projects/${project}/preview-links`, { method: 'PUT', body: JSON.stringify({ enabled }) });

const secretsPath = (org: string, project: string) => `/api/v1/admin/organizations/${org}/projects/${project}/secrets`;
export const saveSecret = (org: string, project: string, input: VariableInput) =>
  request<ProjectVariable>(secretsPath(org, project), { method: 'POST', body: JSON.stringify(input) });
export const deleteSecret = (org: string, project: string, secret: ProjectVariable) =>
  request<void>(`${secretsPath(org, project)}/${secret.id}?revision=${secret.revision}`, { method: 'DELETE' });
