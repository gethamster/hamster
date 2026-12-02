export type SystemRoute = { conversation: string | null; project: string | null };
export function isSystemHash(hash: string | null | undefined): boolean;
export function systemRoute(hash: string | null | undefined): SystemRoute;
export function systemHash(route?: { conversation?: string | null; project?: string | null }): string;
