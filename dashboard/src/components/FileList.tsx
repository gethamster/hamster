import { DividedList } from "./DividedList";
import { FileText } from "lucide-react";
import { ListRow } from "./ListRow";
import "./file-list.css";

export function FileList({
  files,
  onOpen,
  view = "list",
}: {
  view?: "list" | "grid" | "cloud";
  files: { id: string; title: string }[];
  onOpen: (id: string) => void;
}) {
  return (
    <DividedList divided={view === "list"} className={`file-list file-list-${view}`} aria-label="Artifacts">
      {files.map((file) => (
        <li key={file.id}>
          <ListRow
            icon={<FileText size={20} strokeWidth={view === "grid" ? 1 : 1.5} aria-hidden="true" />}
            title={file.title}
            onClick={() => onOpen(file.id)}
          />
        </li>
      ))}
    </DividedList>
  );
}
