import { NetworkError } from "./api-errors.mjs";
import { PRODUCT_NAME } from "./product-name.mjs";
import type { MessageAttachment } from "./components/MessageAttachments";
export { isTransientError } from "./api-errors.mjs";
export type Session = {
  federationMode?: 'off' | 'dashboard' | 'tenant';
  hostedAccount?: boolean;
  accountSiteProfileUrl?: string;
  desktopAuthorization?: string;
  user: { id: string; name: string; email: string | null };
  csrfToken: string;
  organizations: { id: string; name: string; canManageOrganization: boolean }[];
  projects: { id: string; name: string; orgId: string; backendProjectId?: string | null; executionConfigured?: boolean; telemetryConfigured?: boolean; canReadGit?: boolean; canManageAccess?: boolean; canManageSource?: boolean; archived?: boolean; maintenanceFeedback?: boolean }[];
  canManageInstance: boolean;
};
export type ThreadCommand = (action: string, payload?: Record<string, unknown>) => Promise<any>;
let session: Session | null = null;
export function setApiSession(value: Session | null) { session = value; }
export function apiSession() { return session; }
/** Whether the session can open a project's Source settings: an organization manager, or a member who manages the project's repositories. Settings shows the page by this rule. */
export function canOpenProjectSource(session: Session | null, projectId: string) {
  const project = session?.projects.find(item => item.id === projectId);
  return !!project && (!!project.canManageSource || !!session?.organizations.find(org => org.id === project.orgId)?.canManageOrganization);
}
export class ApiError extends Error {
  /** `stored`: a thread message command failed after the message was stored in the thread. */
  constructor(message: string, public status: number, public code?: string, public stored = false) { super(message); }
}
/** `fetch` rejects with a TypeError when the network or server is unreachable; say so in words. */
async function studioFetch(path: string, options: RequestInit) {
  try { return await fetch(path, options); }
  catch (cause) { throw cause instanceof TypeError ? new NetworkError({ cause }) : cause; }
}
async function responseError(response: Response): Promise<ApiError> {
  const error = await response.json().catch(() => ({}));
  if (response.status === 401) window.dispatchEvent(new Event('studio-session-expired'));
  // A body without `error` came from a proxy, not the server: say what kind of failure it was.
  const fallback = response.status === 502 || response.status === 504
    ? `${PRODUCT_NAME} didn’t answer in time. Refresh to check whether the change went through.`
    : response.status === 503 ? `${PRODUCT_NAME} is temporarily unavailable. Try again in a few minutes.`
    : response.status >= 500 ? `${PRODUCT_NAME} hit an unexpected error. Refresh the page.`
    : response.status === 403 ? 'You don’t have access to this. Ask an admin of this instance for access.'
    : response.status === 404 ? `${PRODUCT_NAME} can’t find this. Refresh the page.`
    : `${PRODUCT_NAME} couldn’t complete that request. Refresh the page.`;
  return new ApiError(typeof error?.error === 'string' ? error.error : fallback, response.status, typeof error?.code === 'string' ? error.code : undefined, error?.stored === true);
}
export async function request<T = any>(path: string, options: RequestInit = {}): Promise<T> {
  const headers = new Headers(options.headers);
  // JSON is the default body; a caller sending raw bytes (a File) names its own type.
  if (typeof options.body === 'string' && !headers.has('Content-Type')) headers.set('Content-Type', 'application/json');
  if (options.method && options.method !== 'GET') headers.set('X-Studio-CSRF', session?.csrfToken || '');
  const response = await studioFetch(path, { ...options, headers, credentials: 'same-origin' });
  if (!response.ok) throw await responseError(response);
  if (response.status === 204) return undefined as T;
  return response.json();
}
export type ConditionalResult<T> =
  | { status: 304; etag: string | null }
  | { status: 200; data: T; etag: string | null };
/** Conditional GET using `If-None-Match`. Returns `{ status: 304 }` without parsing JSON when unchanged. */
export async function requestConditional<T = any>(
  path: string,
  etag: string | null,
  options: RequestInit = {},
): Promise<ConditionalResult<T>> {
  const headers = new Headers(options.headers);
  if (etag) headers.set('If-None-Match', etag);
  const response = await studioFetch(path, { ...options, headers, credentials: 'same-origin' });
  if (response.status === 304) {
    return { status: 304, etag: response.headers.get('ETag') ?? etag };
  }
  if (!response.ok) throw await responseError(response);
  return { status: 200, data: await response.json(), etag: response.headers.get('ETag') };
}
export const operationId = () => crypto.randomUUID();
export function post<T = any>(path: string, body: unknown) {
  return request<T>(path, { method: 'POST', body: JSON.stringify(body) });
}
/** A file is uploaded to its thread. */
export type AttachmentTarget = { threadId: string };
/** Sends the file's bytes as the body. */
export async function uploadAttachment(target: AttachmentTarget, file: File): Promise<MessageAttachment> {
  const query = new URLSearchParams({ ...Object.fromEntries(Object.entries(target).filter(([, value]) => value)), name: file.name });
  try {
    return await request<MessageAttachment>(`/api/v1/attachments?${query}`, {
      method: 'POST', body: file, headers: { 'Content-Type': file.type || 'application/octet-stream' },
    });
  } catch (error) {
    // The size cap answers before the handler runs, so it carries no message of its own.
    if (error instanceof ApiError && error.status === 413) throw new ApiError(`${file.name} is over the 1 MB limit per message.`, 413);
    throw error;
  }
}
/** A media item made for the composer, with the one-time link its file goes to. */
export type ComposerMedia = { media: { id: string; mediaType: string; size: number; caption: string }; uploadUrl: string; expiresAt: string };
/** Hex SHA-256 of a file's bytes, which the media upload link is bound to. */
async function sha256(file: Blob) {
  const digest = await crypto.subtle.digest("SHA-256", await file.arrayBuffer());
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
}
/** Uploads an image or video as a media item of the thread (`media/composer.rs`): the item is made under the
 * signed-in session, then its file goes to the upload link. It shows on the thread once a message refers to it. */
export async function uploadMedia(threadId: string, file: File): Promise<ComposerMedia["media"]> {
  const made = await post<ComposerMedia>("/api/v1/media", {
    threadId, mediaType: file.type, size: file.size, sha256: await sha256(file), caption: file.name,
  });
  const uploaded = await request<{ media: ComposerMedia["media"] }>(made.uploadUrl, {
    method: "PUT", body: file, headers: { "Content-Type": file.type || "application/octet-stream" },
  });
  return uploaded.media;
}
const pendingCommands = new Map<string,{operationId:string;expectedVersion?:number;action:string;payload:Record<string,unknown>}>();
export async function command(id: string, version: number | undefined, action: string, payload: Record<string, unknown> = {}) {
  const key=JSON.stringify([session?.user.id,id,action,payload]);
  const storageKey=`studio:${session?.user.id}:pending:${key}`;
  let body=pendingCommands.get(key);
  if(!body){try{body=JSON.parse(sessionStorage.getItem(storageKey)||"null")||undefined;}catch{}}
  if(!body){body={operationId:operationId(),expectedVersion:version,action,payload};}
  pendingCommands.set(key,body);try{sessionStorage.setItem(storageKey,JSON.stringify(body));}catch{}
  try{
    const result=await post(`/api/v1/threads/${encodeURIComponent(id)}/commands`,body);
    pendingCommands.delete(key);try{sessionStorage.removeItem(storageKey);}catch{}return result;
  }catch(error){
    // Retry uncertain outcomes with the same content and operation identity.
    if(error instanceof ApiError && error.status<500){pendingCommands.delete(key);try{sessionStorage.removeItem(storageKey);}catch{}}
    throw error;
  }
}
/** A thread message stored in the thread that Chief did not receive: its original command. */
export type UndeliveredMessage = { operationId: string; expectedVersion: number | null; action: string; payload: Record<string, unknown> };
/** Resends the original command unchanged. Its operation ID makes the retry deliver the
 * stored message once; it adds no second message to the thread. */
export function resendCommand(id: string, message: UndeliveredMessage) {
  return post(`/api/v1/threads/${encodeURIComponent(id)}/commands`, message);
}
export async function consumeNdjson(path: string, onEvent: (event: any) => void, signal: AbortSignal, onContact?: () => void) {
  const response = await studioFetch(path, { credentials: 'same-origin', signal });
  if (!response.ok) throw await responseError(response);
  onContact?.();
  const reader = response.body?.getReader();
  if (!reader) return;
  const decoder = new TextDecoder();
  let pending = '';
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (value?.byteLength) onContact?.();
      pending += decoder.decode(value, { stream: !done });
      const lines = pending.split('\n'); pending = lines.pop() || '';
      for (const line of lines) if (line.trim()) onEvent(JSON.parse(line));
      if (done) { if (pending.trim()) onEvent(JSON.parse(pending)); break; }
    }
  } finally {
    // Parsing or consumer errors can leave a response open. Release it before reconnecting.
    await reader.cancel().catch(() => {});
  }
}
