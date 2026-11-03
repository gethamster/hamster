import { post, request } from './api';
export type ProviderScope = 'personal' | 'instance';
export type ProviderField = { id: string; label: string; secret: boolean; multiline: boolean; required: boolean; defaultValue: string };
export type ProviderMethod = { id: string; name: string; instruction: string; fields: ProviderField[]; flow?: 'credentials'|'oauth' };
export type LibraryProvider = { id: string; name: string; category: string; slot: string; methods: ProviderMethod[] };
export type ProviderConnection = { id: string; libraryId: string; method: string; name: string; scope: ProviderScope | 'organization'; configuration: Record<string,string>; state: 'pending'|'active'|'error'|'revoking'; selected: boolean; revision: number; canManage: boolean; reconnect: boolean };
export async function loadProviders(signal?: AbortSignal) {
  const [library, connections] = await Promise.all([
    request<{providers:LibraryProvider[];canManageInstance:boolean}>('/api/v1/provider-library',{signal}),
    request<{connections:ProviderConnection[];canManageInstance:boolean}>('/api/v1/providers',{signal}),
  ]);
  return {library:library.providers,connections:connections.connections,canManageInstance:library.canManageInstance};
}
export function connectProvider(provider: LibraryProvider, method: string, scope: ProviderScope, name: string, values: Record<string,string>, operationId: string, existing?: ProviderConnection) {
  return existing
    ? post(`/api/v1/providers/${existing.id}/credentials`,{revision:existing.revision,scope,values})
    : post('/api/v1/providers',{operationId,libraryId:provider.id,method,scope,name,values});
}
export function changeProvider(connection: ProviderConnection, action: 'select'|'revoke') {
  return post(`/api/v1/providers/${connection.id}`,{action,revision:connection.revision});
}
export type ProviderSignIn = { attemptId: string; authorizationUrl: string; userCode?: string };
export function startProviderSignIn(provider: LibraryProvider, method: string, scope: ProviderScope, name: string, operationId: string, existing?: ProviderConnection) {
  return post<ProviderSignIn>('/api/v1/providers/oauth/start', {libraryId:provider.id,method,scope,name,operationId,...(existing?{connectionId:existing.id,revision:existing.revision}:{})});
}
export function providerSignInStatus(attemptId: string, signal?: AbortSignal) {
  return request<{status:'pending'|'connected'|'error'|'cancelled';message?:string}>(`/api/v1/providers/oauth/${attemptId}`,{signal});
}
export function cancelProviderSignIn(attemptId: string) {
  return post(`/api/v1/providers/oauth/${attemptId}/cancel`,{});
}
