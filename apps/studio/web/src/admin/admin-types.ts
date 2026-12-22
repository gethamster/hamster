export type OrganizationPage = 'people' | 'units' | 'projects' | 'groups' | 'roles' | 'access' | 'activity';
export type Named = { id: string; name: string };
/** A tier: one of the three default roles (1 Read only, 2 Contributor, 3 Admin). */
export type Tier = Named & { tier: number; actions: string[]; canGrant?: boolean };
/** A person's access as Settings > People shows it. `tier.source` is `role` when an admin set it in Studio. */
export type MemberAccess = {
  tier: { grantId: string; roleId: string; name: string; tier: number; source: string } | null;
  accountSite: 'admin' | 'member' | null;
  projects: { grantId: string; projectId: string; projectName: string; roleId: string; name: string; tier: number }[];
  customRoles: { grantId: string; roleId: string; roleName: string; resourceId: string; resourceName: string; effect: string }[];
};
export type Member = Named & { email?: string | null; active: boolean; kind: string; access?: MemberAccess };
export type Unit = Named & { parent_id?: string | null };
export type Project = Named & { version?: number; unit_id?: string | null; repositoryName?: string | null; executionConfigured?: boolean; archived?: boolean };
export type Group = Named & { members?: Member[] };
export type Role = Named & { actions: string[]; builtin: boolean };
export type AccessRole = Role & { canGrant: boolean };
export type Resource = Named & { kind: string; parentId?: string | null; projectId?: string | null; private?: boolean; context?: string | null };
export type Activity = { id: number; action: string; created_at: string; actorName?: string | null; targetName?: string | null; detail?: Record<string, unknown>; operation?: string | null; setting?: string | null; succeeded?: boolean | null };
export type AdminData = { units: Unit[]; projects: Project[]; groups: Group[]; roles: Role[]; tiers?: Tier[]; members: Member[]; memberCount?: number; resources: Resource[]; actions: string[]; audit: Activity[]; repositories?: Named[]; repositoriesUnavailable?: boolean };
export type AccessData = Pick<AdminData, 'projects' | 'members' | 'groups' | 'resources'> & { roles: AccessRole[]; tiers?: Tier[] };
export type ProjectAccessOptions = { project: Named; members: Pick<Member, 'id' | 'name' | 'active' | 'kind'>[]; groups: Named[]; roles: AccessRole[]; tiers?: Tier[]; resources?: Resource[] };
export type Grant = { id: string; resource_id: string; subject_type: string; subject_id: string; roleName: string; subjectName?: string; scopeName?: string; effect: string; actions: string[]; depth: number; delegable: boolean; canRevoke: boolean; expires_at?: string | null };
export type Access = { resource: Resource & { private: boolean }; grants: Grant[]; effectiveActions: string[]; canChangeInheritance: boolean };
/** Buttons pass `toastId`; forms pass `onFormError` so rejected and uncertain changes stay with their fields.
 * `onConflict` hears that the change was refused because someone else changed the same thing first. */
export type Mutate = (path: string, body: unknown, options?: { method?: string; toastId?: string; onFormError?: (message: string) => void; onConflict?: () => void }) => Promise<boolean>;
export type PageProps = { data: AdminData; base: string; busy: boolean; mutate: Mutate };
export type AccessPageProps = Omit<PageProps, 'data'> & { data: AccessData; canManageOrganization?: boolean };
export const pageTitles: Record<OrganizationPage, string> = { people: 'People', units: 'Business units', projects: 'Projects', groups: 'Groups', roles: 'Roles', access: 'Access', activity: 'Activity' };
export const isOrganizationPage = (page: string): page is OrganizationPage => page in pageTitles;
export const actionLabels: Record<string, string> = { read: 'View', create: 'Create work', comment: 'Comment', edit: 'Edit', review: 'Review', approve: 'Approve', execute: 'Run agents and builds', release: 'Publish releases', git_read: 'Read Git', git_write: 'Write Git', git_merge: 'Merge Git', manage_access: 'Manage access', manage_org: 'Manage organization', delegate: 'Delegate permissions' };
export const kindLabels: Record<string, string> = { organization: 'Organization', business_unit: 'Business unit', project: 'Project', thread: 'Thread', document: 'Document', conversation: 'Conversation', attachment: 'Attachment', run: 'Run', preview: 'Preview', release: 'Release', finding: 'Finding' };
export const personLabel = (person: Member) => person.email ? `${person.name} · ${person.email}` : person.name;
export const permissions = (actions: string[]) => [...new Set(actions)].map(action => actionLabels[action] || action.replaceAll('_', ' ')).join(', ');
/** Actions only the Admin role holds; a custom role cannot include them. */
export const adminOnlyActions = ['manage_access', 'manage_org', 'delegate'];
/** The tier the account site's role gives: admin is Admin, member is Contributor. */
export const accountSiteTier: Record<string, number> = { admin: 3, member: 2 };
/** What each default role allows, in the words People and Roles use. */
export const tierSummary = (tier: number) => tier >= 3 ? 'Everything, including managing access and the workspace'
  : tier === 2 ? 'Everything except managing access and the workspace' : 'View, comment and read Git';
