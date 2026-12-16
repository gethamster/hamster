export type SettingsScope = "personal" | "instance" | "organization" | "project";

export type SettingsSearchEntry = {
  id: string;
  title: string;
  scope: SettingsScope;
  scopeLabel: string;
  badge: string;
  description: string;
  hash: string;
  keywords: string[];
};

export type SettingsSearchSession = {
  organizations?: { id: string; name?: string; canManageOrganization?: boolean }[];
  projects?: { id: string; orgId: string; name: string; archived?: boolean; canManageAccess?: boolean; canManageSource?: boolean }[];
  canManageInstance?: boolean;
};

export function buildSettingsSearchIndex(context?: {
  session?: SettingsSearchSession | null;
  orgId?: string;
  projectId?: string;
}): SettingsSearchEntry[];

export function searchSettings(
  query: string,
  context?: {
    session?: SettingsSearchSession | null;
    orgId?: string;
    projectId?: string;
  },
): { entry: SettingsSearchEntry; score: number }[];
