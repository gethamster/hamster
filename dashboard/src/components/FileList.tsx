import { FileText } from "lucide-react";
import { ListRow } from "./ListRow";
import "./file-list.css";

export function FileList({
  files,
  onOpen,
}: {
  files: { id: string; title: string }[];
  onOpen: (id: string) => void;
}) {
  return (
    <ul className="file-list" aria-label="Artifacts">
      {files.map((file) => (
        <li key={file.id}>
          <ListRow
            icon={<FileText size={20} aria-hidden="true" />}
            title={file.title}
            onClick={() => onOpen(file.id)}
          />
        </li>
      ))}
    </ul>
  );
}
