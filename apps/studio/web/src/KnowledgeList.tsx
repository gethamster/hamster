import { BookOpen, FileCheck2, FilePenLine, FileText } from "lucide-react";
import { Button } from "./components/ui/button";
import { Badge } from "./components/ui/badge";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./components/ui/table";
import { displayTitle } from "./display-title.mjs";
import { knowledgeTypeLabel, standingLabel } from "./knowledge.mjs";
import type { Summary } from "./knowledge-types";

export function KnowledgeIcon({ item }: { item: Summary }) {
  const Icon = item.type?.toLowerCase() === "term" ? BookOpen
    : item.standing === "accepted" ? FileCheck2 : item.standing === "proposed" ? FilePenLine : FileText;
  return <span className="knowledge-icon"><Icon size={16} strokeWidth={1.5} aria-hidden="true" /></span>;
}
export function KnowledgeStanding({ item }: { item: Summary }) {
  return <Badge className="knowledge-standing" data-standing={item.standing}>{standingLabel(item.standing)}</Badge>;
}
export function KnowledgeList({ items, layout, selectedId, onOpen, onPrefetch }: {
  items: Summary[]; layout: "grid" | "table"; selectedId?: string | null;
  onOpen: (id: string) => void; onPrefetch: (id: string) => void;
}) {
  if (layout === "grid") return <ul className="knowledge-cards" aria-label="Knowledge items">{items.map(item => <li key={item.id}>
    <Button variant="ghost" className="knowledge-card" aria-pressed={item.id === selectedId}
      onClick={() => onOpen(item.id)} onFocus={() => onPrefetch(item.id)} onPointerEnter={() => onPrefetch(item.id)}>
      <span className="knowledge-card-type"><KnowledgeIcon item={item} />{knowledgeTypeLabel(item.type)}</span>
      <span className="knowledge-card-title">{displayTitle(item)}</span>
      {item.snippet && <span className="knowledge-summary">{item.snippet}</span>}
      <KnowledgeStanding item={item} />
    </Button>
  </li>)}</ul>;
  return <Table surface="plain" className="knowledge-table" aria-label="Knowledge items">
    <TableHeader><TableRow><TableHead>Name</TableHead><TableHead className="knowledge-type-column">Type</TableHead><TableHead>Status</TableHead></TableRow></TableHeader>
    <TableBody>{items.map(item => <TableRow key={item.id} data-state={item.id === selectedId ? "selected" : undefined}>
      <TableCell><Button variant="ghost" className="knowledge-table-title" onClick={() => onOpen(item.id)}
        onFocus={() => onPrefetch(item.id)} onPointerEnter={() => onPrefetch(item.id)} aria-current={item.id === selectedId ? "true" : undefined}>
        <KnowledgeIcon item={item} /><span className="knowledge-title-content"><span>{displayTitle(item)}</span>{item.snippet && <span className="knowledge-summary">{item.snippet}</span>}</span>
      </Button></TableCell>
      <TableCell className="knowledge-type-column">{knowledgeTypeLabel(item.type)}</TableCell>
      <TableCell><KnowledgeStanding item={item} /></TableCell>
    </TableRow>)}</TableBody>
  </Table>;
}
