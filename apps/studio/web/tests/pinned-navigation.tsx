import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { AuthBoundary } from '../src/auth/AuthBoundary';
import { WorkspaceNavigation } from '../src/components/WorkspaceNavigation';
import { initializeAppearance } from '../src/appearance.mjs';
import '../src/index.css';

// The sidebar as App lays it out, with one pin and the `#uncertain=` sentence App passes after an
// unpin whose outcome is not known (`pinsUncertain`).
const pinsUncertain = new URLSearchParams(window.location.hash.slice(1)).get('uncertain') ?? '';
const target = { section: 'Threads' as const, threadId: 'pinned-thread', id: 'pinned-thread', title: 'Pricing review' };
const noop = () => {};
initializeAppearance(window, document);
createRoot(document.getElementById('root')!).render(<StrictMode><AuthBoundary>
  <div className="app-shell has-navigation">
    <WorkspaceNavigation creating={false} systemActive={false} threadsActive pins={[{ target, title: target.title, description: 'Thread', active: false }]}
      onNewThread={noop} onSystem={noop} onThreads={noop} onOpenPin={noop} onUnpin={noop} onSettings={noop}
      orgId="org" onOrganizationChange={noop} projects={[{ id: 'project', name: 'Studio' }]} projectId="project" onProjectChange={noop}
      pinsUncertain={pinsUncertain} />
  </div>
</AuthBoundary></StrictMode>);
