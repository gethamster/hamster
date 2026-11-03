import { Folder } from "lucide-react";
import { PillPicker } from "./PillPicker";

export function ProjectPicker({ projects, value, onChange, compact = false }: {
  projects: { id: string; name: string }[]; value: string; onChange: (id: string) => void; compact?: boolean;
}) {
  if (!projects.length) return null;
  const displayName = (name: string) => ["control", "knowledge"].includes(name) ? name[0].toUpperCase() + name.slice(1) : name;
  const name = displayName(projects.find(project => project.id === value)?.name || "Choose project");
  return <div className={`nav-project${compact ? " nav-project-compact" : ""}`}>
    <PillPicker variant="ghost" ariaLabel={compact ? `Project: ${name}` : "Project"} value={value} onChange={onChange}
      compactIcon={compact ? <Folder size={16} /> : undefined}
      options={projects.map(project => ({ value: project.id, label: displayName(project.name) }))} />
  </div>;
}
