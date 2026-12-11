import React, { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { FirstRunGuide } from '../src/chief/FirstRunGuide';
import { ChatComposer } from '../src/components/ChatComposer';
import { AuthBoundary } from '../src/auth/AuthBoundary';
import '../src/index.css';

declare global { interface Window { setSourceConnected?: (connected: boolean) => void } }

/** The first-run guide as Chief's page shows it. The test flips `sourceConnected` as the page's own
 * setup read does once a Save lands. */
function Fixture() {
  const [sourceConnected, setSourceConnected] = useState(false);
  const [draft, setDraft] = useState('');
  useEffect(() => { window.setSourceConnected = setSourceConnected; }, []);
  const status = { sourceConnected, localAgentConnected: false, codingSubscription: false, hostedCoding: true, ourGitAvailable: false, ourGitCreationAvailable: false };
  return <main className="mx-auto max-w-3xl p-6">
    <FirstRunGuide userId="owner" orgId="org-1" projectId="project-1" status={status} connectGuideUrl="https://example.test/connect" onSourceSaved={() => {}} onBrowserOnly={() => {}} onHide={() => {}} busy={false} />
    <ChatComposer label="Message Chief" value={draft} submitLabel="Send message" textareaProps={{ id: 'system-message', placeholder: 'Ask Chief anything…', onChange: event => setDraft(event.target.value) }} onSubmit={() => {}} />
  </main>;
}
createRoot(document.getElementById('root')!).render(<AuthBoundary><Fixture /></AuthBoundary>);
