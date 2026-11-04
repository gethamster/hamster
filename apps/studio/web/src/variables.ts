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
const path = (org: string, project: string) => `/api/v1/admin/organizations/${org}/projects/${project}/variables`;
export const loadVariables = (org: string, project: string, signal?: AbortSignal) =>
  request<{ projectId: string; variables: ProjectVariable[] }>(path(org, project), { signal });
export const saveVariable = (org: string, project: string, input: VariableInput) =>
  request<ProjectVariable>(path(org, project), { method: 'POST', body: JSON.stringify(input) });
export const deleteVariable = (org: string, project: string, variable: ProjectVariable) =>
  request<void>(`${path(org, project)}/${variable.id}?revision=${variable.revision}`, { method: 'DELETE' });
