import { useEffect, useMemo, useRef, useState } from 'react';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { SettingsNote, SettingsSection } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { Providers, type ProvidersHeader } from './Providers';
import { Models } from './Models';
import { loadModelSettings, type ModelSettings } from './model-settings';
import { LATER, chiefHasNoModel, chiefModelChosen, needsModelChoice, skipModelChoice, skippedModelChoice, usableModelConnection } from './first-model.mjs';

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

/**
 * Whether Chief has no model, for the Chief page: `admin` when this person can choose one, else `member`. Null while
 * settings load or when they cannot load, so a failed read never hides the composer. While it is missing, checked
 * again every few seconds, so the composer returns once someone chooses a model.
 */
export function useMissingChiefModel(active: boolean) {
  const [missing, setMissing] = useState<'admin' | 'member' | null>(null);
  const stillMissing = !!missing;
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    const check = () => loadModelSettings(controller.signal)
      .then(settings => setMissing(!chiefHasNoModel(settings) ? null : settings.canManageInstance ? 'admin' : 'member'), () => undefined);
    if (!stillMissing) void check();
    const timer = stillMissing ? window.setInterval(() => { if (!document.hidden) void check(); }, 4000) : undefined;
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [active, stillMissing]);
  return missing;
}

// The first-run page names the jobs by what they do, not by their Settings names.
const stepRoleNames = { discovery: 'Chief', delivery: 'Delivery (coding work)' } as const;

/** First-run step: connect a model and choose the one Chief uses, or skip with the way back. */
export function FirstModel({ userId, onDone }: { userId: string; onDone: () => void }) {
  const [settings, setSettings] = useState<ModelSettings>();
  useEffect(() => {
    const controller = new AbortController();
    const load = () => loadModelSettings(controller.signal).then(setSettings).catch(() => undefined);
    void load();
    // Providers saves on its own; follow it so the model choice appears once one connects.
    const timer = window.setInterval(() => { if (!document.hidden) void load(); }, 4000);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, []);
  const [header, setHeader] = useState<ProvidersHeader | null>(null);
  const connected = !!settings?.connections.some(usableModelConnection);
  const chosen = chiefModelChosen(settings);
  // The model list makes this page taller than most windows: bring Done into view once it applies.
  const done = useRef<HTMLButtonElement>(null);
  useEffect(() => { if (chosen) done.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' }); }, [chosen]);

  // Providers names its own view; on the list it is the step's heading, inside a provider it leads back to the list.
  const providerView = header && typeof header.title !== 'string' ? header.title : null;

  return <PageContent width="standard">
    <PageHeader title="Choose Chief’s model" />
    {/* One left edge: headings, sentences and group labels line up with the cards. */}
    <div className="grid gap-10 [&_[data-slot=settings-note]]:px-0 [&_[data-slot=settings-section-heading]]:px-0">
      <SettingsSection variant="step" label="1. Connect a provider" actions={!providerView && header?.actions}
        description="Use an API key, a Claude or ChatGPT subscription, or a local model. Studio checks a key with its provider before it saves it.">
        {/* Inside a step, the provider view's own title reads below the step heading, at body size. */}
        {providerView && <div className="mb-1 [&_.panel-title-typography]:text-sm!">{providerView}</div>}
        <Providers scope="instance" embedded onHeaderChange={setHeader} />
      </SettingsSection>
      <SettingsSection variant="step" label="2. Pick Chief’s model"
        description={connected ? 'Default is the model for Chief and for delivery (coding work) unless you choose another one below.' : 'Connect a provider first, then pick a model from it here.'}>
        {connected && <Models scope="instance" embedded onOpenProviders={() => undefined} onSaved={setSettings} roleNames={stepRoleNames} />}
      </SettingsSection>
      <div className="grid gap-2">
        <div className="flex flex-wrap gap-2">
          <Button ref={done} disabled={!chosen} onClick={onDone}>Done</Button>
          <Button variant="ghost" onClick={() => { skipModelChoice(userId); onDone(); }}>Skip for now</Button>
        </div>
        <SettingsNote>{LATER}</SettingsNote>
      </div>
    </div>
  </PageContent>;
}
