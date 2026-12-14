import { useEffect, useState } from 'react';
import { Models } from './Models';
import { Providers, type ProvidersHeader } from './Providers';
import { PageTabs } from './components/PageTabs';
import { PanelContentHeader } from './components/PanelContentHeader';
import type { ProviderScope } from './provider-connections';

export type InferenceView = 'connections' | 'models';

/** Provider credentials and model defaults share the scope chosen in Settings navigation. */
export function InferenceSettings({ scope, initialView = 'connections', onViewChange, onOpenInstance }: {
  scope: ProviderScope;
  initialView?: InferenceView;
  onViewChange?: (view: InferenceView) => void;
  onOpenInstance?: () => void;
}) {
  const [view, setView] = useState<InferenceView>(initialView);
  const [connectionHeader, setConnectionHeader] = useState<ProvidersHeader | null>(null);
  useEffect(() => { setView(initialView); }, [scope, initialView]);
  const chooseView = (next: InferenceView) => {
    setView(next);
    onViewChange?.(next);
  };
  return <PageTabs variant="tabs" ariaLabel="Inference sections" value={view} onChange={chooseView}
    items={[{ value: 'connections', label: 'Connections' }, { value: 'models', label: 'Models' }]}
    renderHeader={tabs => <PanelContentHeader
      title={view === 'connections' ? connectionHeader?.title ?? 'Inference' : 'Inference'}
      tabs={tabs} actions={view === 'connections' ? connectionHeader?.actions : undefined} />}
  >
    {view === 'connections'
      ? <Providers key={scope} scope={scope} embedded onHeaderChange={setConnectionHeader} onOpenInstance={onOpenInstance} />
      : <Models key={scope} scope={scope} embedded onOpenProviders={() => chooseView('connections')} />}
  </PageTabs>;
}
