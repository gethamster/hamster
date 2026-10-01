import { FileText } from "lucide-react";
import { Button } from "@/components/ui/button";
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
          <Button
            variant="ghost"
            className="file-list-row"
            onClick={() => onOpen(file.id)}
          >
            <FileText size={20} aria-hidden="true" />
            <span>{file.title}</span>
          </Button>
        </li>
      ))}
    </ul>
  );
}
