import { History } from 'lucide-react';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { SettingsStatus } from '@/components/SettingsSection';
import type { AdminData } from './admin-types';
const labels: Record<string, string> = {
  'unit.create': 'Created business unit', 'project.create': 'Created project', 'project.connect': 'Connected repository',
  'group.create': 'Created group', 'group.membership': 'Updated group membership',
  'role.create': 'Created role', 'role.update': 'Updated role', 'access.grant': 'Granted access',
  'access.revoke': 'Revoked access', 'access.inheritance': 'Changed access inheritance', 'resource.move': 'Changed access parent',
  'member.suspend': 'Suspended member', 'member.restore': 'Restored member', 'membership.change': 'Updated member access',
  'authz.bootstrap': 'Created organization', 'access.owner_cap': 'Updated ownership permissions',
  thread_create: 'Created thread', 'document.update': 'Updated document', document_review: 'Reviewed document',
  request_review: 'Requested review', feedback: 'Added feedback', finding: 'Added finding', resolve_finding: 'Resolved finding',
  accept: 'Accepted work', release: 'Updated release', metadata: 'Updated thread', message: 'Sent message',
  'membership.status': 'Updated member access',
};
export function ActivityPage({ data }: { data: AdminData }) {
  return <><PanelContentHeader title="Activity" />
    {!data.audit.length && <SettingsStatus label="No recent activity." />}
    <DividedList card>{data.audit.map(event => <DetailRow key={event.id} icon={<History size={16} />} title={labels[event.action] || event.action.replaceAll(/[._-]/g, ' ').replace(/^./, char => char.toUpperCase())}
      meta={<>{event.actorName && <span>{event.actorName}{event.targetName ? ` · ${event.targetName}` : ''} · </span>}<time dateTime={event.created_at}>{new Date(event.created_at).toLocaleString()}</time></>} />)}</DividedList>
  </>;
}
