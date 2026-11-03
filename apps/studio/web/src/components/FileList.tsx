import { useListLayout } from "./useListLayout";
import { displayTitle } from "../display-title.mjs";
import { DividedList } from "./DividedList";
import { FileText } from "lucide-react";
import { ListRow } from "./ListRow";
import "./file-list.css";

export function FileList({
  files,
  onOpen,
  view: selectedView,
}: {
  view?: "list" | "grid" | "cloud";
  files: { id: string; title: string; path?: string }[];
  onOpen: (id: string) => void;
}) {
  const [preferredView] = useListLayout();
  const view = selectedView || preferredView;
  return (
    <DividedList divided={view === "list"} className={`file-list file-list-${view}`} aria-label="Artifacts">
      {files.map((file) => (
        <li key={file.id}>
          <ListRow
            icon={<FileText size={20} strokeWidth={view === "grid" ? 1 : 1.5} aria-hidden="true" />}
            title={displayTitle(file)}
            onClick={() => onOpen(file.id)}
          />
        </li>
      ))}
    </DividedList>
  );
}
