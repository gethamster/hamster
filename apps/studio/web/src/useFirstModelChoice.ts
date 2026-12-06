import { useEffect, useMemo, useState } from 'react';
import { loadModelSettings } from './model-settings';
import { needsModelChoice, skippedModelChoice } from './first-model.mjs';

/**
 * Whether to ask this administrator for Chief’s model: Chief has no model yet, even with a
 * connected provider, and they have not skipped the step. Answers `undefined` until model settings load, and
 * `false` when they cannot load, so a failed read never blocks Studio.
 */
export function useFirstModelChoice(userId: string, canManageInstance: boolean) {
  const [needed, setNeeded] = useState<boolean>();
  const checkModel = useMemo(() => canManageInstance && !skippedModelChoice(userId), [userId, canManageInstance]);
  useEffect(() => {
    if (!checkModel) { setNeeded(undefined); return; }
    const controller = new AbortController();
    const deadline = setTimeout(() => {
      controller.abort();
      setNeeded(false);
    }, 15_000);
    loadModelSettings(controller.signal)
      .then(settings => { if (!controller.signal.aborted) setNeeded(needsModelChoice(settings)); })
      .catch(() => { if (!controller.signal.aborted) setNeeded(false); })
      .finally(() => clearTimeout(deadline));
    return () => { clearTimeout(deadline); controller.abort(); };
  }, [userId, checkModel]);
  return { needed: checkModel ? needed : false, finish: () => setNeeded(false) };
}

export type MissingChiefModel = { role: 'admin' | 'member'; administrators: string[] };

/**
 * Whether Chief has no model, for the Chief page: `admin` when this person can choose one, else `member`
 * along with the names of administrators who can. Null while settings load or when they cannot load, so
 * a failed read never hides the composer. While it is missing, checked again every few seconds, so the
 * composer returns once someone chooses a model.
 */
export function useMissingChiefModel(active: boolean) {
  const [missing, setMissing] = useState<MissingChiefModel | null>(null);
  const stillMissing = !!missing;
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    const check = () => loadModelSettings(controller.signal)
      .then(settings => setMissing(
        settings.chiefHasModel !== false
          ? null
          : {
              role: settings.canManageInstance ? 'admin' : 'member',
              administrators: Array.isArray(settings.administrators)
                ? settings.administrators.filter((name): name is string => typeof name === 'string' && !!name.trim())
                : [],
            },
      ), () => undefined);
    if (!stillMissing) void check();
    const timer = stillMissing ? window.setInterval(() => { if (!document.hidden) void check(); }, 4000) : undefined;
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [active, stillMissing]);
  return missing;
}
