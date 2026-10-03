import type { ComponentProps } from "react";
import { FileText, ListChecks, Route } from "lucide-react";
import { PanelActions } from "./PanelActions";

const icons = { brief: FileText, criteria: ListChecks, plan: Route };

/** Primary documents share the panel navigation and retain contextual routes. */
export function PrimaryArtifactNavigation({ items, value, onChange, panels }: {
  items: { id: string; kind: string; label: string }[];
  value: string;
  onChange: (id: string) => void;
  panels: ComponentProps<typeof PanelActions>["items"];
}) {
  return <PanelActions items={[
    ...items.map(item => ({
      label: item.label,
      icon: icons[item.kind as keyof typeof icons] || FileText,
      active: item.id === value,
      onClick: () => onChange(item.id),
    })),
    ...panels,
  ]} />;
}
