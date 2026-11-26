import { BuildConnection } from './Infrastructure';
import { ProjectSettings, type ProjectSettingsProps } from './components/ProjectSettings';

export function ProjectBuildSettings(props: ProjectSettingsProps) {
  return <ProjectSettings {...props} title="Build" empty="No project available">
    {project => <BuildConnection key={project} org={props.orgId} project={project} />}
  </ProjectSettings>;
}
