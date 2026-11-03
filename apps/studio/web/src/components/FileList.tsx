import { useListLayout } from "./useListLayout";
import { displayTitle } from "../display-title.mjs";
import { DividedList } from "./DividedList";
import { FileText } from "lucide-react";
import { ListRow } from "./ListRow";
import { Button } from "./ui/button";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table";
import "./file-list.css";

export function FileList({
  files,
  onOpen,
  view: selectedView,
  label = "Artifacts",
  selectedId,
}: {
  view?: "list" | "grid" | "cloud" | "table";
  label?: string;
  selectedId?: string;
  files: { id: string; title: string; path?: string; subtitle?: string; type?: string; status?: string }[];
  onOpen: (id: string) => void;
}) {
  const [preferredView] = useListLayout();
  const view = selectedView || preferredView;
  if (view === "table") return <Table aria-label={label} className="file-table">
    <TableHeader><TableRow><TableHead>Name</TableHead><TableHead>Type</TableHead><TableHead>Status</TableHead></TableRow></TableHeader>
    <TableBody>{files.map(file => <TableRow key={file.id} data-state={file.id === selectedId ? "selected" : undefined} onClick={() => onOpen(file.id)}>
      <TableCell><Button variant="ghost" className="file-table-title" title={displayTitle(file)} onClick={event => { event.stopPropagation(); onOpen(file.id); }}><FileText size={16} aria-hidden="true" /><span>{displayTitle(file)}</span></Button></TableCell>
      <TableCell title={file.type}>{file.type}</TableCell><TableCell title={file.status}>{file.status}</TableCell>
    </TableRow>)}</TableBody>
  </Table>;
  return (
    <DividedList divided={view === "list"} className={`file-list file-list-${view}`} aria-label={label}>
      {files.map((file) => (
        <li key={file.id}>
          <ListRow
            icon={<FileText size={20} strokeWidth={view === "grid" ? 1 : 1.5} aria-hidden="true" />}
            title={displayTitle(file)}
            subtitle={file.subtitle}
            trailing={view === "grid" ? undefined : file.status}
            onClick={() => onOpen(file.id)}
          />
        </li>
      ))}
    </DividedList>
  );
}
