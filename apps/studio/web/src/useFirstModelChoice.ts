import { useMemo, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { apiSession } from './api';
import { loadModelSettings, type ModelSettings } from './model-settings';
import { needsModelChoice, skippedModelChoice } from './first-model.mjs';
import { settingsQueryKey } from './workspace-query-keys.mjs';

function loadModelSettingsWithDeadline(signal?: AbortSignal, onTimeout?: () => void): Promise<ModelSettings> {
  return new Promise<ModelSettings>((resolve, reject) => {
    const controller = new AbortController();
    let settled = false;
    const finish = (fn: () => void) => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      signal?.removeEventListener('abort', onAbort);
      fn();
    };
    const onAbort = () => {
      controller.abort();
      finish(() => reject(new DOMException('Aborted', 'AbortError')));
    };
    if (signal) {
      if (signal.aborted) {
        onAbort();
        return;
      }
      signal.addEventListener('abort', onAbort, { once: true });
    }
    const deadline = setTimeout(() => {
      controller.abort();
      onTimeout?.();
      finish(() => reject(new DOMException('Timed out', 'AbortError')));
    }, 15_000);
    loadModelSettings(controller.signal).then(
      value => finish(() => resolve(value)),
      error => finish(() => reject(error)),
    );
  });
}

/**
 * Whether to ask this administrator for Chief’s model: Chief has no model yet, even with a
 * connected provider, and they have not skipped the step. Answers `undefined` until model settings load, and
 * `false` when they cannot load, so a failed read never blocks Studio.
 */
export function useFirstModelChoice(userId: string, canManageInstance: boolean) {
  const [finishedFor, setFinishedFor] = useState<string | null>(null);
  const [timedOutFor, setTimedOutFor] = useState<string | null>(null);
  const checkModel = useMemo(() => canManageInstance && !skippedModelChoice(userId), [userId, canManageInstance]);
  const query = useQuery<ModelSettings>({
    queryKey: settingsQueryKey('', '', userId, 'models', 'settings'),
    enabled: checkModel,
    staleTime: 30_000,
    retry: false,
    queryFn: ({ signal }) => loadModelSettingsWithDeadline(signal, () => setTimedOutFor(userId)),
  });
  const needed = !checkModel || finishedFor === userId || timedOutFor === userId
    ? false
    : query.isLoading
      ? undefined
      : query.data
        ? needsModelChoice(query.data)
        : false;
  return { needed, finish: () => setFinishedFor(userId) };
}

export type MissingChiefModel = { role: 'admin' | 'member'; administrators: string[] };

/**
 * Whether Chief has no model, for the Chief page: `admin` when this person can choose one, else `member`
 * along with the names of administrators who can. Null while settings load or when they cannot load, so
 * a failed read never hides the composer. While it is missing, checked again every few seconds, so the
 * composer returns once someone chooses a model.
 */
export function useMissingChiefModel(active: boolean): MissingChiefModel | null {
  const userId = apiSession()?.user.id || '';
  const query = useQuery<ModelSettings>({
    queryKey: settingsQueryKey('', '', userId, 'models', 'settings'),
    enabled: active,
    staleTime: 30_000,
    retry: false,
    refetchInterval: q => (
      active
      && (typeof document === 'undefined' || !document.hidden)
      && q.state.data?.chiefHasModel === false
        ? 4000
        : false
    ),
    queryFn: ({ signal }) => loadModelSettings(signal),
  });
  const settings = query.data;
  if (!active || !settings || settings.chiefHasModel !== false) return null;
  return {
    role: settings.canManageInstance ? 'admin' : 'member',
    administrators: Array.isArray(settings.administrators)
      ? settings.administrators.filter((name): name is string => typeof name === 'string' && !!name.trim())
      : [],
  };
}
