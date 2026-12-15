import { QueryClient } from '@tanstack/react-query';
import { apiSession } from './api';

/**
 * Settings pages show the last answer at once and refresh it in the background (stale-while-revalidate).
 * The cache lives in memory with this signed-in workspace: never in browser storage, and gone on sign-out or expiry.
 */
export const settingsCache = new QueryClient({ defaultOptions: { queries: { gcTime: 30 * 60_000 } } });

/** Keyed by member, so a second sign-in in the same tab never sees the first one's answers. */
export const settingsKey = (...parts: (string | undefined)[]) => ['settings', apiSession()?.user.id ?? '', ...parts] as const;

export const cachedSettings = <T,>(key: readonly unknown[]) => settingsCache.getQueryData<T>(key) ?? null;
export function rememberSettings<T>(key: readonly unknown[], value: T | null) {
  if (value === null) settingsCache.removeQueries({ queryKey: key, exact: true });
  else settingsCache.setQueryData(key, value);
}

if (typeof window !== 'undefined') {
  const clearSettingsCache = () => settingsCache.clear();
  window.addEventListener('studio-session-expired', clearSettingsCache);
  window.addEventListener('studio-session-ended', clearSettingsCache);
}
