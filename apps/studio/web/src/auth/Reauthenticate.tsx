import { useState } from 'react';
import { Button } from '../components/ui/button';
import { useAuth } from './AuthBoundary';
import { signOut } from './sign-out';

export function Reauthenticate({ message = 'Sign in again to continue managing identity security.' }: { message?: string }) {
  const { logout } = useAuth();
  const [busy, setBusy] = useState(false);
  return <div className="grid gap-2">
    <p className="text-sm">{message}</p>
    <Button variant="secondary" className="justify-self-start" disabled={busy} onClick={() => {
      setBusy(true);
      void signOut(logout).then(done => { if (!done) setBusy(false); });
    }}>{busy ? 'Signing out…' : 'Sign in again'}</Button>
  </div>;
}
