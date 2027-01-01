import { post, request } from './api';
export type ProviderScope = 'personal' | 'instance';
export type ProviderField = { id: string; label: string; secret: boolean; multiline: boolean; required: boolean; choices?: {value:string;label:string}[]; defaultValue: string };
export type ProviderMethod = { id: string; name: string; instruction: string; fields: ProviderField[]; flow?: 'credentials'|'oauth' };
export type ProviderCapability = 'inference' | 'network' | 'build' | 'source';
export type LibraryProvider = { capability?: ProviderCapability; id: string; name: string; category: string; slot: string; methods: ProviderMethod[] };
export type ProviderConnection = { capability?: ProviderCapability; id: string; libraryId: string; method: string; name: string; scope: ProviderScope | 'organization'; configuration: Record<string,string>; state: 'pending'|'active'|'error'|'revoking'; selected: boolean; revision: number; canManage: boolean; reconnect: boolean;
  /** Why coding does not use this connection now; null when it does. */
  unused?: string | null };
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
export type ProviderSignIn = { attemptId: string; authorizationUrl: string; userCode?: string; codeEntry?: boolean };
export function startProviderSignIn(provider: LibraryProvider, method: string, scope: ProviderScope, name: string, operationId: string, existing?: ProviderConnection) {
  return post<ProviderSignIn>('/api/v1/providers/oauth/start', {libraryId:provider.id,method,scope,name,operationId,...(existing?{connectionId:existing.id,revision:existing.revision}:{})});
}
export function providerSignInStatus(attemptId: string, signal?: AbortSignal) {
  return request<{status:'pending'|'saving'|'connected'|'error'|'cancelled';message?:string}>(`/api/v1/providers/oauth/${attemptId}`,{signal});
}
export function cancelProviderSignIn(attemptId: string) {
  return post(`/api/v1/providers/oauth/${attemptId}/cancel`,{});
}
/** Hands the code the provider's page showed back to the sign-in; `retry` means sign in again at the new link. */
export function submitProviderSignInCode(attemptId: string, code: string) {
  return post<{status:'pending'}|{status:'retry';authorizationUrl:string;message:string}>(`/api/v1/providers/oauth/${attemptId}/code`,{code});
}
