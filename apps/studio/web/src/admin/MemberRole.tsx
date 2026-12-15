import { useState } from 'react';
import { Button } from '@/components/ui/button';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { Choice } from './AdminControls';
import { accountSiteTier, type Member, type Mutate, type Project, type Tier } from './admin-types';

const tierName = (tiers: Tier[], tier: number | undefined) => tiers.find(item => item.tier === tier)?.name;
const accountSiteRole = (tiers: Tier[], accountSite: string) => tierName(tiers, accountSiteTier[accountSite]) ?? accountSite;

/** A person's workspace role as one line: "Read only (set here; account site: Contributor)". */
export function roleSummary(person: Member, tiers: Tier[]): string {
  const access = person.access;
  if (!access?.tier && access?.projects.length && !access.accountSite) return 'Chosen projects only';
  if (!access?.tier) return access?.accountSite ? `No role (account site: ${accountSiteRole(tiers, access.accountSite)})` : 'No role';
  const name = tierName(tiers, access.tier.tier) ?? access.tier.name;
  if (access.tier.source === 'role' && access.accountSite) return `${name} (set here; account site: ${accountSiteRole(tiers, access.accountSite)})`;
  return name;
}

/** Project roles and custom roles that change what the person can do beside their workspace role. */
export function roleDetails(person: Member, tiers: Tier[]): string[] {
  const access = person.access;
  if (!access) return [];
  return [
    ...access.projects.map(item => `${tierName(tiers, item.tier) ?? item.name} on ${item.projectName}`),
    ...access.customRoles.map(item => `${item.effect === 'deny' ? 'Denied ' : ''}${item.roleName} on ${item.resourceName}`),
  ];
}

/** Change a person's workspace role and their project roles. On a hosted instance the account site sets the highest
 * role, so only that role and lower ones are offered; choosing the account-site role again removes the role set here. */
export function MemberRole({ person, tiers, projects, orgId, base, busy, mutate, onDone }: {
  person: Member; tiers: Tier[]; projects: Project[]; orgId: string; base: string; busy: boolean; mutate: Mutate; onDone: () => void;
}) {
  const access = person.access;
  const ceiling = access?.accountSite ? accountSiteTier[access.accountSite] : undefined;
  const offered = tiers.filter(tier => ceiling === undefined || tier.tier <= ceiling);
  const [workspaceRole, setWorkspaceRole] = useState(access?.tier?.roleId ?? '');
  const [project, setProject] = useState('');
  const [projectRole, setProjectRole] = useState('');
  async function saveWorkspaceRole() {
    const chosen = tiers.find(tier => tier.id === workspaceRole);
    if (!chosen) return;
    const setHere = access?.tier?.source === 'role' ? access.tier : null;
    if (setHere && chosen.tier === ceiling) {
      if (await mutate(`${base}/grants/${setHere.grantId}`, {}, { method: 'DELETE', toastId: 'admin:member-role' })) onDone();
      return;
    }
    if (await mutate(`${base}/grants`, { resourceId: orgId, subjectType: 'user', subjectId: person.id, roleId: chosen.id }, { toastId: 'admin:member-role' })) onDone();
  }
  async function saveProjectRole() {
    if (!project || !projectRole) return;
    if (await mutate(`${base}/grants`, { resourceId: project, subjectType: 'user', subjectId: person.id, roleId: projectRole }, { toastId: 'admin:member-project-role' })) {
      setProject(''); setProjectRole('');
    }
  }
  return <div className="grid gap-4">
    <div className="grid gap-2">
      <Choice label="Workspace role" items={offered} value={workspaceRole} onValueChange={setWorkspaceRole} disabled={busy} />
      {access?.accountSite && <p className="text-sm text-muted-foreground">The account site gives {person.name} the {accountSiteRole(tiers, access.accountSite)} role. You can lower this role here, but not raise it.</p>}
      <Button size="sm" className="justify-self-start" disabled={busy || !workspaceRole || workspaceRole === access?.tier?.roleId} onClick={() => void saveWorkspaceRole()}>Save workspace role</Button>
    </div>
    <div className="grid gap-2">
      <h4 className="text-sm font-medium">Project roles</h4>
      <p className="text-sm text-muted-foreground">A project role replaces the workspace role on that project.</p>
      {!!access?.projects.length && <DividedList card>{access.projects.map(item => <DetailRow key={item.grantId} icon={null} title={item.projectName} meta={tierName(tiers, item.tier) ?? item.name}
        actions={<Button size="sm" variant="secondary" disabled={busy} aria-label={`Remove ${item.projectName} role for ${person.name}`}
          onClick={() => void mutate(`${base}/grants/${item.grantId}`, {}, { method: 'DELETE', toastId: 'admin:member-project-role' })}>Remove</Button>} />)}</DividedList>}
      <Choice label="Project" items={projects} value={project} onValueChange={setProject} disabled={busy} />
      <Choice label="Project role" items={offered} value={projectRole} onValueChange={setProjectRole} disabled={busy} />
      <Button size="sm" variant="secondary" className="justify-self-start" disabled={busy || !project || !projectRole} onClick={() => void saveProjectRole()}>Set project role</Button>
    </div>
  </div>;
}
