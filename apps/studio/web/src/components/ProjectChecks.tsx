import { useId } from "react";
import { Checkbox } from "./ui/checkbox";
import { Badge } from "./ui/badge";
import { Field, FieldDescription, FieldLabel, FieldLegend, FieldSet } from "./ui/field";

type Project = { id: string; name: string; orgId?: string };

/** The projects one agent connection works in, in the order they were ticked: the first is its default. A connection
 * stays in one organization, so once a project is ticked, other organizations' projects can't be. `home` is a saved
 * connection's default, which can't change. */
export function ProjectChecks({ projects, value, home, disabled, onChange }: {
  projects: Project[]; value: string[]; home?: string; disabled?: boolean; onChange: (value: string[]) => void;
}) {
  const ticked = home ? [home, ...value.filter(id => id !== home)] : value;
  const homeOrg = projects.find(project => project.id === ticked[0])?.orgId;
  const toggle = (id: string) => onChange(ticked.includes(id) ? ticked.filter(item => item !== id) : [...ticked, id]);
  const several = projects.length > 1;
  const id = useId();
  return <FieldSet className="gap-3">
    <FieldLegend variant="label">Projects</FieldLegend>
    {projects.map(project => {
      const fixed = disabled || project.id === home || (!!homeOrg && !!project.orgId && project.orgId !== homeOrg);
      return <Field key={project.id} orientation="horizontal" data-disabled={fixed}>
        <Checkbox id={`${id}-${project.id}`} checked={ticked.includes(project.id)} disabled={fixed} onCheckedChange={() => toggle(project.id)} />
        <FieldLabel htmlFor={`${id}-${project.id}`} className="font-normal">
          {project.name}
          {several && project.id === ticked[0] && <Badge variant="secondary">Default</Badge>}
        </FieldLabel>
      </Field>;
    })}
    {several && <FieldDescription>The agent works in the Default project unless it names another.</FieldDescription>}
  </FieldSet>;
}
