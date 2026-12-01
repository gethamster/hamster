import { JumpToLatest } from "./components/JumpToLatest";
import { useState, type CSSProperties, type ReactNode } from "react";
import "@/components/reorderable-panels.css";
import "@/components/resize-handle.css";
import { ChangeReviewActions, ChangeReviewHeader } from "@/ChangeReviewHeader";
import { EvidenceCheckNotice } from "@/EvidenceCheckNotice";
import { ChangeCollection } from "@/ChangeCollection";
import type { ReleaseChange } from "@/release-changes";
import { RevisionArtifact } from "@/RevisionArtifact";
import type { RunEntry } from "@/revision-runs.mjs";
import { Menu } from "@base-ui/react/menu";
import { CircleCheck, FileText, History, KeyRound, MessageCircle, Plus, Share2 } from "lucide-react";
import { Choice, Field, FormActions, formClass } from "@/admin/AdminControls";
import { ActionMenuContent } from "@/components/ActionMenuContent";
import { BackButton } from "@/components/BackButton";
import { ChatComposer } from "@/components/ChatComposer";
import { ConfirmInline } from "@/components/ConfirmInline";
import { DetailRow } from "@/components/DetailRow";
import { DividedList } from "@/components/DividedList";
import { EmptyList } from "@/components/EmptyList";
import { EvidenceDisclosure } from "@/components/EvidenceDisclosure";
import { FileList } from "@/components/FileList";
import { ListDisplay, cardViews } from "@/components/ListDisplay";
import { ListRow } from "@/components/ListRow";
import { ListToolbar } from "@/components/ListToolbar";
import { LoadingPulse } from "@/components/LoadingPulse";
import { MessageBubble } from "@/components/MessageBubble";
import { PageHeader } from "@/components/PageHeader";
import { PageTabs } from "@/components/PageTabs";
import { PanelActions } from "@/components/PanelActions";
import { PanelAddAction } from "@/components/PanelAddAction";
import { PanelContentHeader } from "@/components/PanelContentHeader";
import { PersonAvatar } from "@/components/PersonAvatar";
import { PillPicker } from "@/components/PillPicker";
import { SearchInput } from "@/components/SearchInput";
import { SettingsRow, SettingsSection } from "@/components/SettingsSection";
import { StatusPill } from "@/components/StatusPill";
import { SubmitField } from "@/components/SubmitField";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { toast } from "@/components/ui/sonner";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { AccessView } from "./admin/AccessPage";
import type { Access, AccessData } from "./admin/admin-types";
import { AgentConsentForm, type ConsentView } from "./AgentConsent";
import { GitDeviceDone, GitDeviceForm, type GitDeviceView } from "./GitDevice";
import { AgentWebhook } from "./AgentWebhook";
import { ThreadInbox } from "./ThreadInbox";
import { ThreadTable, type ThreadTableGroup } from "./ThreadTable";
import type { AgentWebhook as Webhook } from "./agent-connections";
import { KnowledgeDocument } from "./KnowledgeDocument";
import { KnowledgeList } from "./KnowledgeList";
import { MarkdownView } from "./MarkdownView";
import type { DocumentView, Summary } from "./knowledge-types";
import { ThreadWork } from "./ThreadWork";
import { TimelineEventLine } from "./TimelineEventLine";
import { MediaCard } from "./MediaCard";
import { mediaCards, messageMediaCard, referencedMedia, walkthroughCard, type MediaCardModel } from "./media-card.mjs";
import { exchangeMessages, mergeJoins, shownMessages, timelineEvents, timelinePlacements, type TimelineEvent } from "./thread-timeline.mjs";
import { foldedNodes } from "./TimelineFold";
import { AboutPill, ClampedText } from "./components/MessageAbout";
import { inTimeOrder } from "./timeline-order.mjs";
import { walkthroughImage, walkthroughRows } from "./walkthrough-line.mjs";
import walkthroughFixture from "./mcp-apps/fixtures/walkthrough.json";
import type { ThreadDetail } from "./thread-shapes";
import { EvidenceView, type Listing } from "./EvidenceSection";
import { CommitId, DetailHeader, DetailTitle, MetaLine, ReleaseDetail } from "./release-parts";

const nothing = () => {};
/** A flow's media have no stored file: each tile shows a drawn stand-in with its caption, so the card's layout is real. */
const standIn = (name: string, video: boolean) => `data:image/svg+xml,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="720" viewBox="0 0 1280 720"><rect width="1280" height="720" fill="#e7ecf5"/><rect x="80" y="80" width="1120" height="560" rx="24" fill="#fff" stroke="#c4cddc" stroke-width="4"/>${video ? '<path d="M600 300v120l100-60z" fill="#7b879c"/>' : ""}<text x="640" y="${video ? 500 : 370}" font-family="sans-serif" font-size="40" text-anchor="middle" fill="#4a5568">${name.replace(/[<>&"]/g, "")}</text></svg>`)}`;
const drawn = (card: MediaCardModel): MediaCardModel => ({ ...card, rows: card.rows.map(row => row.map(tile => ({
  ...tile, src: tile.kind === "video" ? tile.src : standIn(tile.name, false), ...(tile.poster || tile.kind === "video" ? { poster: standIn(tile.name, true) } : {}),
}))) });

/** A stand-in screenshot for a flow's media item, drawn from its caption: no file is fetched. */
function fixtureStill(caption: string, tone: "before" | "after" | null | undefined) {
  const accent = tone === "before" ? "#9ca3af" : "#2563eb";
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400" viewBox="0 0 640 400"><rect width="640" height="400" fill="#f8fafc"/><rect width="640" height="44" fill="#e2e8f0"/><rect x="24" y="72" width="280" height="20" rx="4" fill="#cbd5e1"/><rect x="24" y="108" width="592" height="140" rx="8" fill="#ffffff" stroke="#e2e8f0"/><rect x="48" y="132" width="220" height="14" rx="4" fill="#cbd5e1"/><rect x="48" y="160" width="360" height="14" rx="4" fill="#e2e8f0"/><rect x="48" y="196" width="140" height="32" rx="16" fill="${accent}"/><text x="24" y="300" font-family="sans-serif" font-size="18" fill="#475569">${caption.replace(/[<&>"]/g, "")}</text></svg>`;
  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`;
}

/** A change review or a Releases build with its Evidence section as loaded; Add evidence uploads nothing here. */
function EvidenceScreen({ title, headSha, listing, adding, of }: { title: string; headSha?: string; listing: Listing; adding?: boolean; of: "change" | "build" }) {
  const sides = new Map(listing.media.map(entry => [entry.media.id, entry.attachment.side]));
  return <ReleaseDetail label={title}>
    <DetailHeader><DetailTitle>{title}</DetailTitle>{headSha && <MetaLine><CommitId sha={headSha} length={12} /></MetaLine>}</DetailHeader>
    <EvidenceView key={`${of}:${headSha ?? ""}:${listing.media.length}:${adding ? 1 : 0}`} listing={listing} headSha={headSha} adding={adding} of={of} onAdd={async () => {}}
      linksFor={media => { const still = fixtureStill(media.caption, sides.get(media.id)); return { src: still, still }; }} />
  </ReleaseDetail>;
}
/** The Studio web screens a flow step can name (`web` in src/flows), each the real component given the step's `data`
 * as its props' content, with no API. This map is where flow data meets web components. */
export const WEB_SCREENS: Record<string, (data: unknown) => ReactNode> = {
  "knowledge-list": data => <KnowledgeList {...data as { items: Summary[] }} onOpen={nothing} onPrefetch={nothing} />,
  "knowledge-document": data => <KnowledgeDocument view={data as DocumentView} projectId="tessera" orgId="tessera" currentUserId="" onShared={nothing} onClose={nothing} onSaved={nothing}
    rationale="" setRationale={nothing} decisionError="" pending={false} open={nothing} decide={async () => {}} />,
  /** "fixture" is no connection id (Studio's route takes a UUID), so Test and save is refused before it writes. */
  "agent-webhook": data => <AgentWebhook connectionId="fixture" initial={data as Webhook | null} onClose={nothing} />,
  /** A loaded request; Connect agent, Cancel and Create project go to the loader, which isn't here. */
  "agent-consent": data => <AgentConsentForm view={data as ConsentView} busy={false} error="" onDecide={nothing} onCreateProject={async () => ""} />,
  /** A headless machine's Git sign-in, loaded by its code; Allow and Deny go to the loader, which isn't here. */
  "git-device": data => <GitDeviceForm view={data as GitDeviceView} busy={false} error="" onDecide={nothing} />,
  "git-device-done": data => <GitDeviceDone outcome={data as Parameters<typeof GitDeviceDone>[0]["outcome"]} />,
  /** Studio's threads page with the rows `data.rows` lists: its search, Status filter and grouping, every thread the
   * same way. Nothing here filters, groups or opens. */
  "thread-list": data => {
    const { rows } = data as { rows: { id: string; title: string; description: string; status: string }[] };
    return <ThreadInbox query="" onQuery={nothing} filter={[]} onFilter={nothing} group="None" onGroup={nothing} onAskChief={nothing}>
      {rows.map(row => <ListRow key={row.id} icon={<MessageCircle size={20} aria-hidden="true" />} title={row.title} subtitle={row.description} trailing={row.status} onClick={nothing} />)}
    </ThreadInbox>;
  },
  /** Studio's threads page as it lists threads, one table under the page's header and toolbar, grouped by `data.groups`
   * (a label each, "" for none). Rows hold only text; sorting and opening do nothing. */
  "thread-table": data => {
    const { groups } = data as { groups: ThreadTableGroup[] };
    return <ThreadInbox query="" onQuery={nothing} filter={[]} onFilter={nothing} group={groups.some(group => group.label) ? "Status" : "None"} onGroup={nothing} onAskChief={nothing}>
      <ThreadTable groups={groups} sort={{ key: "updated", direction: "desc" }} onSort={nothing} onOpen={nothing} />
    </ThreadInbox>;
  },
  /** The thread page's work (Changes, Artifacts, Releases, Media, Follows, People), as under its timeline and in its
   * side panel, for a loaded thread; opening rows and starting delivery do nothing. */
  "thread-artifacts": data => {
    const thread = data as ThreadDetail;
    return <ThreadWork panel thread={thread} onOpenArtifact={nothing} onOpenGuidance={nothing} onStartDelivery={nothing}
      drawMedia={tile => ({ ...tile, src: standIn(tile.name, false), ...(tile.poster ? { poster: standIn(tile.name, true) } : {}) })} />;
  },
  /** The thread page's timeline: its messages with what happened around them by time, then its work (not with
   * `data.conversationOnly`), for a loaded thread. Nothing here opens or sends. */
  "thread-timeline": data => {
    const thread = data as ThreadDetail;
    // People's words read as bubbles: thread messages and teammate messages that name the thread,
    // by time, the viewer's own on the right.
    // A person's local-session join rides on their first action; long runs of system lines fold.
    const joined = mergeJoins(timelineEvents(thread), [...shownMessages(thread, thread.messages ?? []), ...exchangeMessages(thread)]
      .sort((a, b) => Date.parse(a.at ?? "") - Date.parse(b.at ?? "")));
    const messages = joined.messages;
    const placed = timelinePlacements(messages, joined.events);
    const media = mediaCards(messages, thread.media, referencedMedia(messages), placed.map(entry => entry.event.at));
    const at = (index: number) => foldedNodes(inTimeOrder<{ at?: string | null; node: ReactNode; event?: TimelineEvent }>([
      ...placed.filter(entry => entry.index === index)
        .map(entry => ({ at: entry.event.at, event: entry.event, node: <TimelineEventLine key={entry.event.key} event={entry.event} onOpenArtifact={nothing} /> })),
      ...media.filter(entry => entry.index === index).map(entry => ({ at: entry.at, node: <MediaCard key={entry.card.key} card={drawn(entry.card)} /> })),
    ]));
    const own = (message: (typeof messages)[number]) => {
      const card = messageMediaCard(message, thread.media);
      return card ? <MediaCard card={drawn(card)} bare /> : undefined;
    };
    return <>
      {messages.map((message, index) => <div key={message.id}>
        {at(index)}
        <MessageBubble id={"exchange" in message ? message.id : undefined} author={message.author} attachments={own(message)}
          about={"about" in message && message.about ? <AboutPill about={message.about} /> : undefined}
          outgoing={"outgoing" in message ? message.outgoing : !!thread.viewerId && message.authorId === thread.viewerId}>{"exchange" in message ? <ClampedText>{message.text}</ClampedText> : message.text}</MessageBubble>
      </div>)}
      {at(messages.length)}
      {!(data as { conversationOnly?: boolean }).conversationOnly && <ThreadWork thread={thread} onOpenArtifact={nothing} onOpenGuidance={nothing} onStartDelivery={nothing} />}
    </>;
  },
  /** The thread page on a desktop with its side panel docked at `data.side` and kept at `data.size` pixels out of
   * `data.span` (its width beside the chat, its height above or below it), as the viewer last left it on any thread.
   * The panes are drawn in place: nothing drags or resizes here. */
  "thread-docked": data => {
    const { side, size, span, thread } = data as { side: "left" | "right" | "top" | "bottom"; size: number; span: number; thread: ThreadDetail };
    const first = side === "left" || side === "top";
    const share = Math.min(0.8, Math.max(0.2, size / span));
    return <div className="reorderable-panels is-split h-[36rem]" data-orientation={side === "left" || side === "right" ? "horizontal" : "vertical"}
      style={{ "--pane-ratio": first ? share : 1 - share } as CSSProperties}>
      <section className="reorderable-panel" data-surface="page" data-position={first ? 1 : 0} aria-label="Chat pane">
        <div className="pane-content">{WEB_SCREENS["thread-timeline"](thread)}</div>
      </section>
      <div className="pane-resizer resize-handle" aria-hidden="true" />
      <section className="reorderable-panel" data-position={first ? 0 : 1} aria-label="Thread work pane">
        <div className="pane-content">{WEB_SCREENS["thread-artifacts"](thread)}</div>
      </section>
    </div>;
  },
  /** The thread page on a desktop with a revision line's View changes open in the side panel at `data.side`, as
   * "thread-docked" draws it: `data.entry` is the timeline's revision entry and `data.loaded` each version's content by
   * revision. The panel's tabs and actions stay put and its content scrolls; `data.scrolled` draws it scrolled that far. */
  "thread-docked-changes": data => {
    const { side, size, span, thread, entry, loaded, scrolled = 0 } = data as {
      side: "left" | "right"; size: number; span: number; thread: ThreadDetail; entry: RunEntry; loaded: Record<string, string>; scrolled?: number;
    };
    const first = side === "left";
    const share = Math.min(0.8, Math.max(0.2, size / span));
    return <div className="reorderable-panels is-split h-[36rem]" data-orientation="horizontal"
      style={{ "--pane-ratio": first ? share : 1 - share } as CSSProperties}>
      <section className="reorderable-panel" data-surface="page" data-position={first ? 1 : 0} aria-label="Chat pane">
        <div className="pane-content">{WEB_SCREENS["thread-timeline"]({ ...thread, conversationOnly: true })}</div>
      </section>
      <div className="pane-resizer resize-handle" aria-hidden="true" />
      <section className="reorderable-panel" data-position={first ? 0 : 1} aria-label="Thread work pane">
        <div className="pane-content" ref={pane => { const body = pane?.querySelector(".knowledge-document-body"); if (body) body.scrollTop = scrolled; }}>
          <RevisionArtifact projectId="tessera" entry={entry} loaded={loaded} onOpenCurrent={nothing} onClose={nothing} />
        </div>
      </section>
    </div>;
  },
  /** The thread page's conversation as a chat: `data.state` "latest" shows it opened at its newest message;
   * "away" shows a reader further up with the Jump to latest button; "new-activity" the same reader after
   * something new arrived, the button saying so. Drawn in place: nothing scrolls here. */
  "thread-at-latest": data => {
    const { state, thread } = data as { state: "latest" | "away" | "new-activity"; thread: ThreadDetail };
    return <div className="relative flex h-[36rem] flex-col overflow-hidden" data-state={state}>
      <div className={state === "latest" ? "mt-auto" : undefined}>{WEB_SCREENS["thread-timeline"]({ ...thread, conversationOnly: true })}</div>
      {state !== "latest" && <JumpToLatest visible unseen={state === "new-activity"} onJump={nothing} />}
    </div>;
  },
  /** The thread page's Walkthrough card for one sandbox generation: each item's caption and side as `data.items`
   * lists them, in index order, drawn with the MCP card fixtures' shared images (by position), since a fixture has no
   * Studio session to fetch a thread's own. */
  "thread-walkthrough": data => {
    const { items } = data as { items: { caption: string; side?: "before" | "after" }[] };
    const shown = items.flatMap((item, index) =>
      walkthroughImage(index, item.caption, item.side, walkthroughFixture[index % walkthroughFixture.length].src) ?? []);
    return <MediaCard card={walkthroughCard({ key: "fixture", rows: walkthroughRows(shown) })} />;
  },
  /** The change review screen's Evidence: before and after side by side, "taken at" an older head. */
  "change-evidence": data => <EvidenceScreen of="change" {...data as { title: string; headSha?: string; listing: Listing; adding?: boolean }} />,
  /** The head of a change review in Releases, as it stands: awaiting approval (with what its evidence check says),
   * approved and waiting for its merge, or merged. */
  "change-review": data => <ReleaseDetail label="Change review">
    <ChangeReviewHeader change={data as ReleaseChange} />
    <EvidenceCheckNotice check={(data as ReleaseChange).evidenceCheck} />
    <ChangeReviewActions change={data as ReleaseChange} busy={false} acceptable={false} onApprove={nothing} onAccept={nothing} onReject={nothing} />
  </ReleaseDetail>,
  /** Releases' list of changes as loaded, in its table: each change by its own title, its thread as context. */
  "change-list": data => <ChangeCollection changes={(data as { changes: ReleaseChange[] }).changes} loading={false} error={false} projectId="fixture" orgId="fixture" />,
  /** A Releases build's Evidence, added by hand. */
  "build-evidence": data => <EvidenceScreen of="build" {...data as { title: string; listing: Listing; adding?: boolean }} />,
  /** A project's access as loaded; every change goes through `mutate`, which here changes nothing. */
  "project-access": data => {
    const { admin, access } = data as { admin: AccessData; access: Access };
    return <AccessView data={admin} base="" busy={false} mutate={async () => false} canManageOrganization projectId={access.resource.id} access={access}
      loading={false} error="" retryable={false} reload={async () => {}} />;
  },
};

const TABS = [{ value: "open", label: "Open" }, { value: "done", label: "Done" }];
const POLICY = [{ value: "auto", label: "Automatic" }, { value: "hold", label: "Hold" }];
const ROLLOUT = "## Rollout\n- Hold **EU-Frankfurt** at 25%\n- Dry run [done](https://tessera.tryhamster.dev)\n\n```sh\nhamster release hold\n```\n\n| Region | Share |\n|---|---|\n| EU-Frankfurt | 25% |";
const FILES = [
  { id: "plan", title: "cutover-plan.md", subtitle: "Priya Sharma · 2h ago", type: "Doc", status: "Working" },
  { id: "walkthrough", title: "walkthrough.mp4", subtitle: "Marcus Rodriguez · yesterday", type: "Video", status: "Done" },
];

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
function Picker({ variant }: { variant?: "field" | "ghost" }) {
  const [value, setValue] = useState(variant === "field" ? "" : "auto");
  return <PillPicker ariaLabel="Release policy" variant={variant} placeholder="Choose a policy" value={value} onChange={setValue} options={POLICY} />;
}
/** The toast specimen: an error, a success, and a persistent error that offers Try again. */
export function ToastSpecimen() {
  const saved = () => toast.success("Release settings saved.", { id: "gallery:success" });
  return <div className="mcp-web-row">
    <Button variant="outline" onClick={() => toast.error("The update request could not be saved. Refresh the page.", { id: "gallery:error" })}>Show error</Button>
    <Button variant="outline" onClick={saved}>Show success</Button>
    <Button variant="outline" onClick={() => toast.error("Hamster is temporarily unavailable. Try again in a few minutes.", {
      id: "gallery:retry", duration: Infinity, closeButton: true, action: { label: "Try again", onClick: saved },
    })}>Show error with retry</Button>
  </div>;
}
function AddAction() {
  const [open, setOpen] = useState(false);
  return <div className="mcp-web-row">
    <PanelAddAction label="Add variable" open={open} onToggle={() => setOpen(!open)} />
    <PanelAddAction compact label="Add variable" open={false} onToggle={nothing} />
  </div>;
}
function Toolbar() {
  const [statuses, setStatuses] = useState<string[]>([]);
  const [scope, setScope] = useState("open");
  const [view, setView] = useState("list");
  return <ListToolbar search={<Search />}
    filters={[{ ariaLabel: "Status", singularLabel: "Status", pluralLabel: "Statuses", values: statuses, onChange: setStatuses, options: [{ value: "open", label: "Open" }, { value: "held", label: "Held" }] }]}
    tabs={{ ariaLabel: "Scope", value: scope, onChange: setScope, items: TABS }}
    actions={<ListDisplay view={view} onView={setView} views={cardViews} />} />;
}
function Submit() {
  const [value, setValue] = useState("");
  return <div className="mcp-web-stack">
    <SubmitField label="Job instruction" submitLabel="Run" placeholder="Describe the job…" value={value} onChange={setValue} onSubmit={() => setValue("")} />
    <SubmitField label="Job instruction" submitLabel="Run" value="Rerun the Frankfurt smoke checks" onChange={nothing} onSubmit={nothing} disabled />
  </div>;
}
function ActionMenu() {
  return <Menu.Root>
    <Menu.Trigger render={<Button variant="outline" size="sm" />}>Thread actions</Menu.Trigger>
    <ActionMenuContent label="Thread actions" side="bottom">
      <Menu.Item className="action-menu-item">Rename</Menu.Item>
      <Menu.Separator className="action-menu-separator" />
      <Menu.Item className="action-menu-item">Archive</Menu.Item>
    </ActionMenuContent>
  </Menu.Root>;
}

/** Studio's ready web components, each rendered live with fixture props, one figure per primitive. */
const PIECES: [name: string, piece: ReactNode][] = [
  ["Button", <div className="mcp-web-stack">
    <div className="mcp-web-row">{(["default", "outline", "secondary", "ghost", "destructive", "link"] as const).map(variant =>
      <Button key={variant} variant={variant}>{variant === "default" ? "Primary" : variant[0].toUpperCase() + variant.slice(1)}</Button>)}</div>
    <div className="mcp-web-row">
      <Button size="sm">Small</Button><Button>Default</Button><Button size="lg">Large</Button>
      <Button size="icon-sm" variant="outline" aria-label="Add"><Plus /></Button><Button disabled>Disabled</Button>
    </div>
  </div>],
  ["StatusPill", <div className="mcp-web-row">
    <StatusPill>Working</StatusPill><StatusPill><CircleCheck size={14} />Verified</StatusPill>
    <Badge variant="secondary">Installed</Badge><Badge variant="destructive">Held</Badge>
  </div>],
  ["Input", <div className="mcp-web-stack">
    <Input placeholder="Project name" /><Input defaultValue="tessera" disabled /><Input defaultValue="Tessera Labs!" aria-invalid />
  </div>],
  ["SearchInput", <Search />],
  ["PillPicker", <div className="mcp-web-stack"><Picker /><Picker variant="field" /><Picker variant="ghost" /></div>],
  ["ChatComposer", <Composer />],
  ["SubmitField", <Submit />],
  ["PageHeader", <PageHeader title="Threads" count={12} actions={<Button size="sm">New thread</Button>} />],
  ["PageTabs", <div className="mcp-web-stack"><Tabs variant="segmented" /><Tabs variant="tabs" /></div>],
  ["ListToolbar", <Toolbar />],
  ["PanelContentHeader", <PanelContentHeader title="History" actions={<Button size="sm" variant="ghost">Show all</Button>} />],
  ["PanelActions", <PanelActions items={[{ label: "Document", icon: FileText, active: true, onClick: nothing }, { label: "History", icon: History, onClick: nothing }, { label: "Share", icon: Share2, disabled: true, onClick: nothing }]} />],
  ["PanelAddAction", <AddAction />],
  ["BackButton", <BackButton label="Back to threads" onClick={nothing} />],
  ["ActionMenuContent", <ActionMenu />],
  ["ListRow", <div>
    <ListRow icon={<FileText size={16} />} title="Frankfurt region label" subtitle="Priya Sharma · 2h ago" trailing="Working" onClick={nothing} />
    <ListRow icon={<FileText size={16} />} title="Frankfurt cutover dry run" subtitle="Marcus Rodriguez · yesterday" trailing="Done" onClick={nothing} />
  </div>],
  ["DividedList and DetailRow", <DividedList card>
    <DetailRow icon={<CircleCheck size={16} />} title="Checks passed" meta="3 files +29 −3" actions={<Button size="sm" variant="outline">Open</Button>} />
    <DetailRow icon={<FileText size={16} />} title="Walkthrough" meta="3 screenshots" />
  </DividedList>],
  ["ConfirmInline", <DividedList card><DetailRow icon={<KeyRound size={16} />} title="DEPLOY_KEY" meta="Secret"
    panel={<ConfirmInline autoFocus={false} label="Delete DEPLOY_KEY" message="Delete DEPLOY_KEY? You cannot undo this." confirmLabel="Delete" onConfirm={nothing} onCancel={nothing} />} /></DividedList>],
  ["FileList", <div className="mcp-web-stack">
    <FileList view="list" files={FILES} onOpen={nothing} /><FileList view="grid" files={FILES} onOpen={nothing} /><FileList view="table" selectedId="plan" files={FILES} onOpen={nothing} />
  </div>],
  ["Settings", <div className="mcp-web-stack">
    <SettingsSection label="Release"><DividedList card><SettingsRow label="Release policy" control={<Picker />} /></DividedList></SettingsSection>
    <form className={formClass} onSubmit={event => event.preventDefault()}>
      <Field label="Name"><Input defaultValue="Tessera" /></Field>
      <Choice label="Region" empty="No region" items={[{ id: "eu", name: "EU-Frankfurt" }, { id: "us", name: "US-East" }]} />
      <FormActions busy={false} />
    </form>
  </div>],
  ["Table", <Table surface="plain"><TableHeader><TableRow><TableHead>Person</TableHead><TableHead>Role</TableHead></TableRow></TableHeader>
    <TableBody><TableRow><TableCell>Marcus Rodriguez</TableCell><TableCell>Approver</TableCell></TableRow><TableRow><TableCell>Jordan Kim</TableCell><TableCell>Editor</TableCell></TableRow></TableBody></Table>],
  ["MarkdownView", <div className="mcp-web-stack"><MarkdownView content={ROLLOUT} frontmatter={false} /><MarkdownView content={ROLLOUT} frontmatter={false} compact /></div>],
  ["EvidenceDisclosure", <EvidenceDisclosure label="Evidence"><p>Smoke checks passed on production.</p></EvidenceDisclosure>],
  ["EmptyList", <div className="mcp-web-stack">
    <EmptyList message="No threads yet" action={{ label: "New thread", onClick: nothing }} />
    <EmptyList message="Couldn’t load threads" role="alert" action={{ label: "Try again", onClick: nothing }} />
  </div>],
  ["LoadingPulse", <div className="mcp-web-loading"><LoadingPulse label="Loading threads" /></div>],
  ["toast", <ToastSpecimen />],
  ["MessageBubble", <div className="mcp-web-stack">
    <MessageBubble author="Jordan Kim">Holding. Ceiling lands by Friday.</MessageBubble>
    <MessageBubble author="You" outgoing>Good, keep the rollback on the thread.</MessageBubble>
    <MessageBubble author="Chief" assistant>I’ll hold EU-Frankfurt at 25% through Resolve week.</MessageBubble>
  </div>],
  ["PersonAvatar", <div className="mcp-web-row"><PersonAvatar name="Lena Okafor" /><PersonAvatar name="Priya Sharma" /><PersonAvatar name="Marcus Rodriguez" /></div>],
];

const GROUPS = [
  { title: "Actions", names: ["Button", "PanelActions", "PanelAddAction", "BackButton", "ActionMenuContent"] },
  { title: "Inputs and forms", names: ["Input", "SearchInput", "PillPicker", "SubmitField", "Settings"] },
  { title: "Navigation", names: ["PageHeader", "PageTabs", "PanelContentHeader", "ListToolbar"] },
  { title: "Lists and content", names: ["ListRow", "DividedList and DetailRow", "FileList", "Table", "MarkdownView", "EvidenceDisclosure"] },
  { title: "Conversation", names: ["MessageBubble", "ChatComposer", "PersonAvatar"] },
  { title: "Status and feedback", names: ["StatusPill", "ConfirmInline", "EmptyList", "LoadingPulse", "toast"] },
];
const WIDE_PIECES = new Set(["ListToolbar", "FileList", "MarkdownView", "MessageBubble"]);

/** Components grouped by purpose, with a consistent stage for each live example. */
export function WebCanvas() {
  return <div className="mcp-web-canvas">{GROUPS.map(group => <section className="component-section" key={group.title} aria-label={group.title}>
    <h2>{group.title}</h2>
    <div className="component-grid">{group.names.map(name => <figure className="component-specimen" data-wide={WIDE_PIECES.has(name) || undefined} key={name}>
      <figcaption>{name}</figcaption>
      <div className="component-stage">{PIECES.find(([pieceName]) => pieceName === name)?.[1]}</div>
    </figure>)}</div>
  </section>)}</div>;
}
