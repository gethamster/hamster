import { useState, type ReactNode } from "react";
import { CircleCheck, FileText } from "lucide-react";
import { BackButton } from "@/components/BackButton";
import { ChatComposer } from "@/components/ChatComposer";
import { DetailRow } from "@/components/DetailRow";
import { DividedList } from "@/components/DividedList";
import { EmptyList } from "@/components/EmptyList";
import { EvidenceDisclosure } from "@/components/EvidenceDisclosure";
import { ListRow } from "@/components/ListRow";
import { LoadingPulse } from "@/components/LoadingPulse";
import { MessageBubble } from "@/components/MessageBubble";
import { PageHeader } from "@/components/PageHeader";
import { PageTabs } from "@/components/PageTabs";
import { PanelContentHeader } from "@/components/PanelContentHeader";
import { PeopleList } from "@/components/PeopleList";
import { PersonAvatar } from "@/components/PersonAvatar";
import { PillPicker } from "@/components/PillPicker";
import { SearchInput } from "@/components/SearchInput";
import { SettingsRow, SettingsSection } from "@/components/SettingsSection";
import { StatusPill } from "@/components/StatusPill";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { KnowledgeDocument } from "./KnowledgeDocument";
import type { DocumentView } from "./knowledge-types";
import "./knowledge.css";

const nothing = () => {};

/** The Studio web screens a flow step can name (`web` in src/flows), each the real component given the step's `data`
 * as its props' content, with no API. This map is where flow data meets web components. */
export const WEB_SCREENS: Record<string, (data: unknown) => ReactNode> = {
  "knowledge-document": data => <KnowledgeDocument view={data as DocumentView} projectId="tessera" onClose={nothing} onSaved={nothing}
    rationale="" setRationale={nothing} pending={false} open={nothing} decide={async () => {}} />,
};

const TABS = [{ value: "open", label: "Open" }, { value: "done", label: "Done" }];

/** The live pieces that keep their own state, as the page that uses them would. */
function Tabs({ variant }: { variant: "segmented" | "tabs" }) {
  const [value, setValue] = useState("open");
  return <PageTabs variant={variant} ariaLabel={`Example ${variant}`} items={TABS} value={value} onChange={setValue} />;
}
function Search() {
  const [value, setValue] = useState("");
  return <SearchInput label="Search threads" value={value} onChange={setValue} />;
}
function Composer() {
  const [value, setValue] = useState("");
  return <ChatComposer label="Message" value={value} onSubmit={() => setValue("")} textareaProps={{ placeholder: "Ask Chief…", onChange: event => setValue(event.target.value) }} />;
}
function Picker() {
  const [value, setValue] = useState("auto");
  return <PillPicker ariaLabel="Release policy" value={value} onChange={setValue} options={[{ value: "auto", label: "Automatic" }, { value: "hold", label: "Hold" }]} />;
}

/** Studio's ready web components, each rendered live with fixture props. */
const PIECES: [name: string, piece: ReactNode][] = [
  ["Button", <div className="mcp-web-row">{(["default", "outline", "secondary", "ghost", "destructive", "link"] as const).map(variant =>
    <Button key={variant} variant={variant}>{variant === "default" ? "Primary" : variant[0].toUpperCase() + variant.slice(1)}</Button>)}</div>],
  ["StatusPill", <div className="mcp-web-row"><StatusPill>Working</StatusPill><StatusPill><CircleCheck size={14} />Verified</StatusPill></div>],
  ["Badge", <div className="mcp-web-row">{(["default", "secondary", "outline", "destructive"] as const).map(variant => <Badge key={variant} variant={variant}>{variant}</Badge>)}</div>],
  ["Input", <Input placeholder="Project name" />],
  ["SearchInput", <Search />],
  ["PillPicker", <Picker />],
  ["ChatComposer", <Composer />],
  ["PageHeader", <PageHeader title="Threads" count={12} actions={<Button size="sm">New thread</Button>} />],
  ["PageTabs", <div className="mcp-web-stack"><Tabs variant="segmented" /><Tabs variant="tabs" /></div>],
  ["PanelContentHeader", <PanelContentHeader title="History" actions={<Button size="sm" variant="ghost">Show all</Button>} />],
  ["BackButton", <BackButton label="Back to threads" onClick={nothing} />],
  ["ListRow", <div>
    <ListRow icon={<FileText size={16} />} title="Frankfurt region label" subtitle="Priya Sharma · 2h ago" trailing="Working" onClick={nothing} />
    <ListRow icon={<FileText size={16} />} title="Frankfurt cutover dry run" subtitle="Marcus Rodriguez · yesterday" trailing="Done" onClick={nothing} />
  </div>],
  ["DividedList and DetailRow", <DividedList card>
    <DetailRow icon={<CircleCheck size={16} />} title="Checks passed" meta="3 files +29 −3" actions={<Button size="sm" variant="outline">Open</Button>} />
    <DetailRow icon={<FileText size={16} />} title="Walkthrough" meta="3 screenshots" />
  </DividedList>],
  ["SettingsSection and SettingsRow", <SettingsSection label="Release"><DividedList card><SettingsRow label="Release policy" control={<Picker />} /></DividedList></SettingsSection>],
  ["Table", <Table surface="plain"><TableHeader><TableRow><TableHead>Person</TableHead><TableHead>Role</TableHead></TableRow></TableHeader>
    <TableBody><TableRow><TableCell>Marcus Rodriguez</TableCell><TableCell>Approver</TableCell></TableRow><TableRow><TableCell>Jordan Kim</TableCell><TableCell>Editor</TableCell></TableRow></TableBody></Table>],
  ["EvidenceDisclosure", <EvidenceDisclosure label="Evidence"><p>Smoke checks passed on production.</p></EvidenceDisclosure>],
  ["EmptyList", <EmptyList message="No threads yet" action={{ label: "New thread", onClick: nothing }} />],
  ["LoadingPulse", <div className="mcp-web-loading"><LoadingPulse label="Loading threads" /></div>],
  ["MessageBubble", <div className="mcp-web-stack">
    <MessageBubble author="Jordan Kim">Holding. Ceiling lands by Friday.</MessageBubble>
    <MessageBubble author="You" outgoing>Good, keep the rollback on the thread.</MessageBubble>
    <MessageBubble author="Chief" assistant>I’ll hold EU-Frankfurt at 25% through Resolve week.</MessageBubble>
  </div>],
  ["PersonAvatar and PeopleList", <div className="mcp-web-stack">
    <div className="mcp-web-row"><PersonAvatar name="Lena Okafor" /><PersonAvatar name="Priya Sharma" /></div>
    <PeopleList people={[{ id: "sarah", name: "Sarah Chen", detail: "Owner" }, { id: "marcus", name: "Marcus Rodriguez", detail: "Approver" }]} />
  </div>],
];

/** Components → Web: Studio's ready web components on one canvas, each with its name. */
export function WebCanvas() {
  return <div className="mcp-web-canvas">{PIECES.map(([name, piece]) => <figure key={name}><figcaption>{name}</figcaption>{piece}</figure>)}</div>;
}
