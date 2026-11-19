import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { AuthBoundary } from '../src/auth/AuthBoundary';
import { WorkspaceNavigation } from '../src/components/WorkspaceNavigation';
import { UncertainLinesContext, useUncertainLines } from '../src/thread-action';
import { useMountEffect } from '../src/hooks/useMountEffect';
import { initializeAppearance } from '../src/appearance.mjs';
import '../src/index.css';

// The sidebar as App lays it out, with one pin and App's uncertain lines. With `#uncertain=<sentence>`,
// an unpin from the sidebar is answered 503 with that sentence, as App's `pin` would be.
const sentence = new URLSearchParams(window.location.hash.slice(1)).get('uncertain');
const target = { section: 'Threads' as const, threadId: 'pinned-thread', id: 'pinned-thread', title: 'Pricing review' };
const noop = () => {};
function Sidebar() {
  const lines = useUncertainLines();
  useMountEffect(() => {
    if (sentence) void lines.run({ kind: 'pins' }, () => Promise.reject(Object.assign(new Error(sentence), { status: 503 })), { toastId: 'threads:pin' });
  });
  return <UncertainLinesContext.Provider value={lines}>
    <div className="app-shell has-navigation">
      <WorkspaceNavigation creating={false} systemActive={false} threadsActive pins={[{ target, title: target.title, description: 'Thread', active: false }]}
        onNewThread={noop} onSystem={noop} onThreads={noop} onOpenPin={noop} onUnpin={noop} onSettings={noop}
        orgId="org" onOrganizationChange={noop} projects={[{ id: 'project', name: 'Studio' }]} projectId="project" onProjectChange={noop} />
    </div>
  </UncertainLinesContext.Provider>;
}
initializeAppearance(window, document);
createRoot(document.getElementById('root')!).render(<StrictMode><AuthBoundary><Sidebar /></AuthBoundary></StrictMode>);
