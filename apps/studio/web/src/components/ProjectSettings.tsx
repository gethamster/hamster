import type { ReactNode } from 'react';
import { useAuth } from '../auth/AuthBoundary';
import { PanelContentHeader } from './PanelContentHeader';

export type ProjectSettingsProps = {
  orgId: string;
  projectId: string;
};

export function ProjectSettings({ orgId, projectId, title, empty, children }: ProjectSettingsProps & {
  title: string;
  empty: string;
  children: (projectId: string) => ReactNode;
}) {
  const { session } = useAuth();
  const current = session.projects.find(project => project.orgId === orgId && project.id === projectId);
  return <section className="grid gap-5" aria-label={title}>
    <PanelContentHeader title={title} />
    {current ? <div key={`${orgId}:${current.id}`}>{children(current.id)}</div>
      : <p className="text-sm text-muted-foreground">{empty}</p>}
  </section>;
}
