import { useEffect, useMemo, useRef, useState } from 'react';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { SettingsNote, SettingsSection } from './components/SettingsSection';
import { Button } from './components/ui/button';
import { Providers, type ProvidersHeader } from './Providers';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Models } from './Models';
import { loadModelSettings, type ModelSettings } from './model-settings';
import { LATER, chiefModelChosen, needsModelChoice, skipModelChoice, skippedModelChoice, usableModelConnection } from './first-model.mjs';

/**
 * Whether to ask this administrator for Chief's model: no usable model is connected and
 * they have not skipped the step. Answers `undefined` until model settings load, and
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

  return <PageContent width="standard">
    <PageHeader title="Choose Chief’s model" />
    <div className="grid gap-8">
      <SettingsSection label="1. Connect a model"
        description="Chief needs a model to answer. Connect one for the whole instance: an OpenRouter key, an Anthropic or OpenAI key, a Claude or ChatGPT subscription, or a local model through an OpenAI-compatible endpoint. Studio checks a key with its provider before it saves it.">
        <PanelContentHeader title={header?.title ?? 'Providers'} actions={header?.actions} />
        <Providers scope="instance" embedded onHeaderChange={setHeader} />
      </SettingsSection>
      {connected && <SettingsSection label="2. Choose Chief’s model" description="Pick the provider and model. The default model applies to Chief and to delivery unless you set them apart.">
        <Models scope="instance" embedded onOpenProviders={() => undefined} onSaved={setSettings} />
      </SettingsSection>}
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
