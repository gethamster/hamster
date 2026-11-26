import { BuildConnection } from './Infrastructure';
import { ProjectSettings, type ProjectSettingsProps } from './components/ProjectSettings';

export function ProjectBuildSettings(props: ProjectSettingsProps) {
  return <ProjectSettings {...props} title="Build" empty="No project available" showHeader={false}>
    {project => <BuildConnection key={project} org={props.orgId} project={project} heading="Build" />}
  </ProjectSettings>;
}
