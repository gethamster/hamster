import { useState } from 'react';
import { Button } from '../components/ui/button';
import { useAuth } from './AuthBoundary';
import { userMessage } from "../api-errors.mjs";

export function Reauthenticate({ message = 'Sign in again to continue managing identity security.' }: { message?: string }) {
  const { logout } = useAuth();
  const [busy, setBusy] = useState(false), [error, setError] = useState('');
  return <div className="grid gap-2">
    <p className="text-sm">{message}</p>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <Button variant="secondary" className="justify-self-start" disabled={busy} onClick={() => {
      setBusy(true); setError('');
      void logout().catch(e => { setError(userMessage(e, 'Could not sign out. Try again.')); setBusy(false); });
    }}>{busy ? 'Signing out…' : 'Sign in again'}</Button>
  </div>;
}
