type Project = { id: string; name: string };
import { Checkbox } from "./ui/checkbox";

/** The further projects one agent connection also works in, beside its first project. */
export function ProjectChecks({ projects, value, disabled, onChange }: {
  projects: Project[]; value: string[]; disabled?: boolean; onChange: (value: string[]) => void;
}) {
  const toggle = (id: string) => onChange(value.includes(id) ? value.filter(item => item !== id) : [...value, id]);
  return <fieldset className="m-0 grid min-w-0 gap-2 border-0 p-0 text-sm">
    <legend className="mb-1.5">Also work in</legend>
    {projects.map(project => <label key={project.id} className="flex items-center gap-2">
      <Checkbox checked={value.includes(project.id)} disabled={disabled} onCheckedChange={() => toggle(project.id)} />{project.name}
    </label>)}
  </fieldset>;
}
