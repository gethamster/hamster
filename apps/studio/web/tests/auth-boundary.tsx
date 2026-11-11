import { StrictMode, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { AuthBoundary, useAuth } from '../src/auth/AuthBoundary';
import '../src/index.css';

function Workspace() {
  const { session, refresh, logout } = useAuth();
  const [draft, setDraft] = useState('');
  return <main>
    <h1>Workspace for {session.user.name}</h1>
    <input aria-label="Draft" value={draft} onChange={event => setDraft(event.target.value)} />
    <button onClick={() => void refresh()}>Check session</button>
    <button onClick={() => void logout()}>Sign out</button>
  </main>;
}

createRoot(document.getElementById('root')!).render(<StrictMode><AuthBoundary><Workspace /></AuthBoundary></StrictMode>);
