import { useState } from 'react';
import { TriangleAlert } from 'lucide-react';
import { Alert } from '../components/ui/alert';
import { Button } from '../components/ui/button';
import { useAuth } from './AuthBoundary';
import { signOut } from './sign-out';

export function Reauthenticate({ message = 'Sign in again to manage your account security.' }: { message?: string }) {
  const { logout } = useAuth();
  const [busy, setBusy] = useState(false);
  return <Alert role="status" variant="warning" className="flex flex-wrap items-start justify-between gap-3 px-3 py-2.5">
    <div className="flex min-w-0 flex-1 items-start gap-2">
      <TriangleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-warning" />
      <p className="min-w-0 text-sm wrap-anywhere">{message}</p>
    </div>
    <Button variant="secondary" size="sm" className="shrink-0" disabled={busy} onClick={() => {
      setBusy(true);
      void signOut(logout).then(done => { if (!done) setBusy(false); });
    }}>{busy ? 'Signing out…' : 'Sign in again'}</Button>
  </Alert>;
}
