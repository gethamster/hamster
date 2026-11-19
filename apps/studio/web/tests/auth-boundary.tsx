import { StrictMode, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { AuthBoundary, useAuth } from '../src/auth/AuthBoundary';
import { request } from '../src/api';
import { keepDraftForSignIn } from '../src/session-expiry.mjs';
import '../src/index.css';

function Workspace() {
  const { session, refresh, logout } = useAuth();
  const [draft, setDraft] = useState('');
  const [failure, setFailure] = useState('');
  return <main>
    <h1>Workspace for {session.user.name}</h1>
    <input aria-label="Draft" value={draft} onChange={event => setDraft(event.target.value)} />
    <button onClick={() => void refresh()}>Check session</button>
    <button onClick={() => void logout()}>Sign out</button>
    <button onClick={() => void request('/api/v1/settings').catch(error => setFailure(error.message))}>
      Open settings
    </button>
    <button onClick={() => {
      const body = JSON.stringify({ text: draft });
      void request('/api/v1/messages', { method: 'POST', body }).catch(error => {
        keepDraftForSignIn(sessionStorage, session.user.id, 'thread', draft);
        setFailure(error.message);
      });
    }}>Send draft</button>
    {failure && <p role="alert">{failure}</p>}
  </main>;
}

createRoot(document.getElementById('root')!).render(<StrictMode><AuthBoundary><Workspace /></AuthBoundary></StrictMode>);
