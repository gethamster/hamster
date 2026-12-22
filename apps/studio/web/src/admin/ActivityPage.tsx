import { History } from 'lucide-react';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { TimelineRun, TimelineRow } from '@/components/TimelineRail';
import { formatHistoryDate } from '../history-timeline.mjs';
import { SettingsStatus } from '@/components/SettingsSection';
import type { Activity, AdminData } from './admin-types';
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
const uuid = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
/** `delivery/general/save` reads as `Delivery`, and `people/suspend` as `People › suspend`; a saved row's own id says nothing to a person. */
const settingName = (setting: string) => setting.split('/').filter(part => part !== 'general' && part !== 'save' && !uuid.test(part)).join(' › ').replaceAll('-', ' ').replace(/^./, char => char.toUpperCase());
const title = (event: Activity) => event.operation === 'settings.update'
  ? event.succeeded === false ? 'Agent tried to change a setting' : 'Agent changed a setting'
  : labels[event.action] || event.action.replaceAll(/[._-]/g, ' ').replace(/^./, char => char.toUpperCase());
export function ActivityPage({ data }: { data: AdminData }) {
  return <><PanelContentHeader title="Activity" />
    {!data.audit.length && <SettingsStatus label="No recent activity." />}
    <TimelineRun dates role="list" aria-label="Workspace activity" className="px-2">{data.audit.map(event => <TimelineRow key={event.id} role="listitem" icon={<History aria-hidden="true" />}
      date={<time dateTime={event.created_at}>{formatHistoryDate(event.created_at)}</time>}>
      <strong className="font-medium">{title(event)}</strong>
      {(event.setting || event.actorName || event.targetName) && <p className="m-0 text-xs text-muted-foreground">{[event.setting && settingName(event.setting), event.actorName, event.targetName].filter(Boolean).join(' · ')}</p>}
    </TimelineRow>)}</TimelineRun>
  </>;
}
