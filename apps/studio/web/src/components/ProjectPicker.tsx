import { Folder, Plus } from "lucide-react";
import { PillPicker } from "./PillPicker";
import "./project-picker.css";

export function ProjectPicker({ projects, value, onChange, onCreateProject, compact = false, variant = "ghost", ariaLabel }: {
  projects: { id: string; name: string }[]; value: string; onChange: (id: string) => void; onCreateProject?: () => void; compact?: boolean; variant?: "ghost" | "field"; ariaLabel?: string;
}) {
  if (!projects.length) return null;
  const displayName = (name: string) => ["control", "knowledge"].includes(name) ? name[0].toUpperCase() + name.slice(1) : name;
  const name = displayName(projects.find(project => project.id === value)?.name || "Choose project");
  return <div className={`nav-project${compact ? " nav-project-compact" : ""}`}>
    <PillPicker variant={variant} ariaLabel={ariaLabel ?? (compact ? `Project: ${name}` : "Project")} value={value} onChange={onChange}
      compactIcon={compact ? <Folder size={16} /> : undefined}
      footerAction={onCreateProject ? { label: "New project", icon: <Plus size={14} />, onAction: onCreateProject } : undefined}
      options={projects.map(project => ({ value: project.id, label: displayName(project.name) }))} />
  </div>;
}
