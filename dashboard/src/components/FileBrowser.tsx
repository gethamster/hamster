import { useState } from "react";
import { Grid2X2, List } from "lucide-react";
import { FileList } from "./FileList";
import { PageContent } from "./PageContent";
import { PanelContentHeader } from "./PanelContentHeader";
import { PanelActions } from "./PanelActions";
import { PageTabs } from "./PageTabs";
import { SearchInput } from "./SearchInput";

export function FileBrowser({ files, onOpen }: {
  files: { id: string; title: string; producer?: string }[];
  onOpen: (id: string) => void;
}) {
  const [view, setView] = useState<"grid" | "list">("grid");
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("All");
  const groups = [...new Set(files.map(file => file.producer || "Custom"))];
  const visible = files.filter(file =>
    (filter === "All" || (file.producer || "Custom") === filter) &&
    file.title.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()));
  return <PageContent spacing="responsive">
    <PanelContentHeader title="Artifacts" actions={<PanelActions ariaLabel="Artifact view" items={[
      { label: "Grid view", icon: Grid2X2, active: view === "grid", onClick: () => setView("grid") },
      { label: "List view", icon: List, active: view === "list", onClick: () => setView("list") },
    ]} />} />
    <div className="file-browser-tools">
      <PageTabs ariaLabel="Filter artifacts" value={filter} onChange={setFilter}
        items={["All", ...groups].map(value => ({ value, label: value }))} />
      <SearchInput label="Search artifacts" value={query} onChange={setQuery} />
    </div>
    <FileList view={view} files={visible} onOpen={onOpen} />
    {!visible.length && <p className="file-browser-empty">No artifacts found</p>}
  </PageContent>;
}
