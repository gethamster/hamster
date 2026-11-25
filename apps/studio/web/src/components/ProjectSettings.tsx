import type { ReactNode } from 'react';
import { useAuth } from '../auth/AuthBoundary';
import { SettingsStatus } from './SettingsSection';
import { PanelContentHeader } from './PanelContentHeader';

export type ProjectSettingsProps = {
  orgId: string;
  projectId: string;
};

export function ProjectSettings({ orgId, projectId, title, empty, children, showHeader = true }: ProjectSettingsProps & {
  title: string;
  empty: string;
  /** A scoped child with creation state can own the same shared header and its actions. */
  showHeader?: boolean;
  children: (projectId: string) => ReactNode;
}) {
  const { session } = useAuth();
  const current = session.projects.find(project => project.orgId === orgId && project.id === projectId);
  return <section className="grid gap-5" aria-label={title}>
    {(showHeader || !current) && <PanelContentHeader title={title} />}
    {current ? <div key={`${orgId}:${current.id}`}>{children(current.id)}</div>
      : <SettingsStatus label={empty} />}
  </section>;
}
