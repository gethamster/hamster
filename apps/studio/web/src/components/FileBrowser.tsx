import { useListLayout } from "./useListLayout";
import { displayTitle } from "../display-title.mjs";
import { ListToolbar } from "./ListToolbar";
import { useState } from "react";
import { FileList } from "./FileList";
import { PageContent } from "./PageContent";
import { PanelContentHeader } from "./PanelContentHeader";
import { ListDisplay } from "./ListDisplay";
import { PageTabs } from "./PageTabs";
import { SearchInput } from "./SearchInput";

export function FileBrowser({ files, onOpen }: {
  files: { id: string; title: string; path?: string; producer?: string }[];
  onOpen: (id: string) => void;
}) {
  const [view, setView] = useListLayout();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("All");
  const groups = [...new Set(files.map(file => file.producer || "Custom"))];
  const visible = files.filter(file =>
    (filter === "All" || (file.producer || "Custom") === filter) &&
    displayTitle(file).toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()));
  return <PageContent spacing="responsive">
    <PanelContentHeader title="Artifacts" />
    <ListToolbar
      filters={<PageTabs ariaLabel="Filter artifacts" value={filter} onChange={setFilter}
        items={["All", ...groups].map(value => ({ value, label: value }))} />}
      search={<SearchInput label="Search artifacts" value={query} onChange={setQuery} />}
      actions={<ListDisplay label="" ariaLabel="Artifact view" group={view}
        onGroup={value => setView(value === "cloud" ? "cloud" : value === "list" ? "list" : "grid")}
        groups={[{ value: "grid", label: "Icons" }, { value: "list", label: "List" }, { value: "cloud", label: "Pills" }]} />}
    />
    <FileList view={view} files={visible} onOpen={onOpen} />
    {!visible.length && <p className="file-browser-empty">No artifacts found</p>}
  </PageContent>;
}
