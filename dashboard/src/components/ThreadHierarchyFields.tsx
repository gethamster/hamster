import { PillPicker } from "./PillPicker";
import "./thread-navigation.css";

export type ThreadKind = "goal" | "initiative" | "work";
export type HierarchyChoice = { id: string; title: string };
export const threadKindOptions = [
  { value: "goal", label: "Goal" },
  { value: "initiative", label: "Initiative" },
  { value: "work", label: "Brief" },
];
export function ThreadHierarchyFields({ kind, parentId, parents, onKind, onParent }: {
  kind: string; parentId: string | null; parents: HierarchyChoice[];
  onKind: (kind: ThreadKind) => void; onParent: (id: string | null) => void;
}) {
  return <div className="thread-hierarchy-fields">
    <div><span>Type</span><PillPicker ariaLabel="Thread type" value={kind}
      options={threadKindOptions} onChange={value => onKind(value as ThreadKind)} /></div>
    {kind !== "goal" && <div><span>Parent</span><PillPicker ariaLabel="Parent thread"
      value={parentId || ""} options={[{ value: "", label: "None" }, ...parents.map(parent => ({ value: parent.id, label: parent.title }))]}
      onChange={value => onParent(value || null)} /></div>}
  </div>;
}
