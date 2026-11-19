type Project = { id: string; name: string };

/** The further projects one agent connection also works in, beside its first project. */
export function ProjectChecks({ projects, value, disabled, onChange }: {
  projects: Project[]; value: string[]; disabled?: boolean; onChange: (value: string[]) => void;
}) {
  const toggle = (id: string) => onChange(value.includes(id) ? value.filter(item => item !== id) : [...value, id]);
  return <fieldset aria-label="Also work in" className="grid gap-1.5 text-sm">
    <legend className="settings-field-label mb-1.5">Also work in</legend>
    {projects.map(project => <label key={project.id} className="flex items-center gap-2">
      <input type="checkbox" checked={value.includes(project.id)} disabled={disabled} onChange={() => toggle(project.id)} />{project.name}
    </label>)}
  </fieldset>;
}
