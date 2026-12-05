import { useEffect, useState } from 'react';
import { Building2 } from 'lucide-react';
import { useAuth } from './AuthBoundary';
import { request } from '../api';
import { Button } from '../components/ui/button';
import { PageShell } from '../components/PageShell';
import { PageContent } from '../components/PageContent';
import { ListPanel } from '../components/ListPanel';
import { ListRow } from '../components/ListRow';
import { LoadingPulse } from '../components/LoadingPulse';
import { userMessage } from "../api-errors.mjs";
import { signOut } from './sign-out';

type Tenant = { id: string; name: string; url: string };

export function HostedDashboard() {
  const { logout } = useAuth();
  const [tenants, setTenants] = useState<Tenant[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  useEffect(() => {
    let current = true;
    request<{ tenants: Tenant[] }>('/auth/tenants')
      .then(result => { if (current) setTenants(result.tenants); })
      .catch(failure => { if (current) setError(userMessage(failure, 'Could not load your teams. Refresh the page.')); })
      .finally(() => { if (current) setLoading(false); });
    return () => { current = false; };
  }, []);
  if (loading && !tenants.length && !error) {
    return <div className="app-shell"><PageShell screenKey="hosted-dashboard"><PageContent fill><LoadingPulse label="Loading…" /></PageContent></PageShell></div>;
  }
  return <div className="app-shell"><PageShell screenKey="hosted-dashboard">
    <ListPanel title="Your teams" actions={<Button variant="ghost" onClick={() => void signOut(logout)}>Sign out</Button>}>
      {loading && <LoadingPulse label="Loading…" />}
      {error && <p role="alert">{error}</p>}
      {!loading && !error && tenants.length === 0 && <p>You have not been added to a team.</p>}
      {tenants.map(tenant => <ListRow key={tenant.id} icon={<Building2 size={18} />} title={tenant.name} onClick={() => window.location.assign(tenant.url)} />)}
    </ListPanel>
  </PageShell></div>;
}
