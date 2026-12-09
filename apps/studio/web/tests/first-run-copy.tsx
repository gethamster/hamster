import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { FirstRunGuide } from '../src/chief/FirstRunGuide';
import { ChiefStart } from '../src/chief/ChiefStart';
import { ChatComposer } from '../src/components/ChatComposer';
import { ThreadBuildGuide } from '../src/ThreadBuildGuide';
import type { TeamWorkStatus } from '../src/thread-shapes';
import { AuthBoundary } from '../src/auth/AuthBoundary';
import '../src/index.css';

function Fixture() {
  const [hidden, setHidden] = useState(false);
  const [draft, setDraft] = useState('');
  const status = { sourceConnected: true, localAgentConnected: new URLSearchParams(location.search).get('agent') === '1', codingSubscription: new URLSearchParams(location.search).get('subscription') === '1', hostedCoding: new URLSearchParams(location.search).get('hosted') !== '0', ourGitAvailable: false, ourGitCreationAvailable: false };
  const thread = new URLSearchParams(location.search).get('thread');
  if (thread) return <main className="mx-auto max-w-3xl p-6"><ThreadBuildGuide orgId="example" status={status} connectGuideUrl="https://example.test/connect" work={{ attention: { waitingFor: { kind: thread === 'waiting' ? 'coding_subscription' : null } }, activity: { kind: 'active' }, codingModel: 'gemini-3-pro' } as TeamWorkStatus} /></main>;
  const composer = <ChatComposer label="Message Chief" value={draft} submitLabel="Send message" textareaProps={{ id: 'system-message', placeholder: 'Ask Chief anything…', onChange: event => setDraft(event.target.value) }} onSubmit={() => {}} />;
  return <main className="mx-auto max-w-3xl p-6">
    {hidden ? <ChiefStart composer={composer} waiting={0} onSuggestion={setDraft} onShowWaiting={() => {}} /> : <>
      <FirstRunGuide userId="copy-check" orgId="example" projectId="example" status={status} connectGuideUrl="https://example.test/connect" onSourceSaved={() => {}} onBrowserOnly={() => setHidden(true)} onHide={() => setHidden(true)} busy={false} />
      {composer}
    </>}
  </main>;
}
createRoot(document.getElementById('root')!).render(<AuthBoundary><Fixture /></AuthBoundary>);
