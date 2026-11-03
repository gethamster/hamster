import { Folder } from "lucide-react";
import { PillPicker } from "./PillPicker";

export function ProjectPicker({ projects, value, onChange, compact = false }: {
  projects: { id: string; name: string }[]; value: string; onChange: (id: string) => void; compact?: boolean;
}) {
  if (!projects.length) return null;
  const name = projects.find(project => project.id === value)?.name || "Choose project";
  return <div className={`nav-project${compact ? " nav-project-compact" : ""}`}>
    {!compact && <span className="nav-project-label">Project</span>}
    <PillPicker ariaLabel={compact ? `Project: ${name}` : "Project"} value={value} onChange={onChange}
      compactIcon={compact ? <Folder size={16} /> : undefined}
      options={projects.map(project => ({ value: project.id, label: project.name }))} />
  </div>;
}
