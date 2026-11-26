import { useState } from "react";
import { BookMarked, ChevronDown, Image, Play, Rocket, UserMinus } from "lucide-react";
import { FOLLOWS_SHOWN, followGroups, followSummary, threadAreas } from "./follows.mjs";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { ThreadArtifactList } from "./ThreadArtifactList";
import { AddPersonAction } from "./components/AddPersonAction";
import { DividedList } from "./components/DividedList";
import { ListRow } from "./components/ListRow";
import { ImageLightbox } from "./components/ImageLightbox";
import { PeopleList } from "./components/PeopleList";
import { WorkGroup } from "./components/WorkGroup";
import { displayTitle } from "./display-title.mjs";
import { mediaTile, type MediaTileImage } from "./media-card.mjs";
import { involvedPeople } from "./thread-artifacts.mjs";
import type { AcceptedKnowledge, ThreadDetail } from "./thread-shapes";

type WorkThread = Pick<ThreadDetail, "id" | "projectId" | "records" | "knowledgeProposals" | "teamWork" | "title" | "members"
  | "localSessions" | "media" | "acceptedKnowledge">;

/**
 * Add person on the People group, for a viewer who may add people to the thread, and Remove beside each participant
 * but the owner. Removing is a record, not access control: a project member can still read the thread.
 */
export type PeopleAdding = {
  orgId: string; onAdd: (userId: string) => boolean | Promise<boolean>; initiallyOpen?: boolean;
  onRemove?: (userId: string) => boolean | Promise<boolean>;
};

/**
 * What the thread produced, in one compact list: its changes, its own documents, releases and media. Under it, apart,
 * the accepted guidance it follows, collapsed to one counted line. People have their own tab in the work panel. The
 * thread page shows it in its side panel or mobile drawer, apart from the conversation. Compact previews may omit
 * Media and Follows.
 */
export function ThreadWork({ thread, onOpenArtifact, onOpenGuidance, onOpenRelease, onStartDelivery, adding, panel = false, drawMedia, view = "all" }: {
  thread: WorkThread;
  onOpenArtifact: (id: string) => void;
  /** Reads an accepted document in the side panel; without it the guidance it follows is not listed. */
  onOpenGuidance?: (id: string) => void;
  onOpenRelease?: () => void;
  onStartDelivery?: () => void;
  adding?: PeopleAdding;
  /** The side panel: with Media and Follows. */
  panel?: boolean;
  /** A journey's artboard draws each tile, since its media have no stored file. */
  drawMedia?: (tile: MediaTileImage) => MediaTileImage;
  /** The work panel gives artifacts and people their own tabs. */
  view?: "all" | "artifacts" | "people";
}) {
  const own = new Set([...(thread.records?.artifacts ?? []).map(artifact => artifact.fileId), ...(thread.knowledgeProposals ?? []).map(proposal => proposal.fileId)]);
  const guidance = panel && onOpenGuidance && thread.projectId ? (thread.acceptedKnowledge ?? []).filter(record => !own.has(record.fileId)) : [];
  const releases = [...(thread.records?.releases ?? [])].sort((a, b) => b.revision - a.revision);
  const media = panel ? (thread.media ?? []).map(item => mediaTile(item)?.image).filter((tile): tile is MediaTileImage => !!tile).map(drawMedia ?? (tile => tile)) : [];
  return <div className="thread-work grid min-w-0 grid-cols-1 gap-4">
    {view !== "people" && <ThreadArtifactList thread={thread} onOpenArtifact={onOpenArtifact} onStartDelivery={onStartDelivery}
      hasRelated={!!(releases.length || media.length)}>
      {releases.map(release => <li key={release.id}><ListRow icon={<Rocket size={18} aria-hidden="true" />}
        title={release.title || `Version ${release.revision}`} singleLine onClick={onOpenRelease} /></li>)}
      <ThreadMedia media={media} />
    </ThreadArtifactList>}
    {view !== "people" && guidance.length > 0 && <ThreadFollows thread={thread} guidance={guidance} onOpen={id => onOpenGuidance?.(id)} />}
    {view !== "artifacts" && <ThreadPeople thread={thread} adding={adding} showHeading={view === "all"} />}
  </div>;
}

/** Media uses the same rows; images open the shared viewer and videos their original file. */
function ThreadMedia({ media }: { media: MediaTileImage[] }) {
  const [open, setOpen] = useState<MediaTileImage | null>(null);
  return <>
    {media.map(tile => <li key={tile.key}><ListRow singleLine title={tile.name}
      icon={tile.kind === "video" ? <Play size={18} aria-hidden="true" /> : <Image size={18} aria-hidden="true" />}
      href={tile.kind === "video" ? tile.src : undefined}
      onClick={tile.kind === "image" ? () => setOpen(tile) : undefined} /></li>)}
    <ImageLightbox image={open} onClose={() => setOpen(null)} />
  </>;
}

/** The accepted guidance the thread follows and did not produce: one closed line that counts it ("Follows 7 decisions
 * and scopes"); opened, grouped by kind with the most relevant first and Show all for the rest. Opening it is
 * remembered per viewer in this browser. A document reads in the side panel at the revision it follows. */
function ThreadFollows({ thread, guidance, onOpen }: { thread: WorkThread; guidance: AcceptedKnowledge[]; onOpen: (id: string) => void }) {
  const [open, setOpen] = useState(() => readFollowsOpen());
  const context = { title: thread.title, areas: threadAreas((thread.records?.artifacts ?? []).map(artifact => artifact.content)) };
  const toggle = (next: boolean) => { setOpen(next); writeFollowsOpen(next); };
  return <section className="min-w-0" aria-label="Follows">
    <Collapsible open={open} onOpenChange={toggle}>
      <CollapsibleTrigger className="group/follows flex min-h-(--height-control) w-full cursor-pointer items-center gap-2 rounded-none border-0 border-t bg-transparent px-0 pt-2 text-left text-sm text-muted-foreground outline-none hover:text-foreground focus-visible:text-foreground">
        <span className="shrink-0 font-medium">Follows</span>
        <span className="min-w-0 flex-1 truncate">{followSummary(guidance)}</span>
        <ChevronDown aria-hidden="true" className="size-4 shrink-0 transition-transform group-data-[panel-open]/follows:rotate-180" />
      </CollapsibleTrigger>
      <CollapsibleContent className="grid grid-cols-1 gap-3 pt-2">
        {followGroups(guidance, context).map(group => <FollowGroup key={group.kind} label={group.label} items={group.items} onOpen={onOpen} />)}
      </CollapsibleContent>
    </Collapsible>
  </section>;
}

/** One kind of followed document: a small label with its count, the most relevant few, then Show all. */
function FollowGroup({ label, items, onOpen }: { label: string; items: AcceptedKnowledge[]; onOpen: (id: string) => void }) {
  const [all, setAll] = useState(false);
  const shown = all ? items : items.slice(0, FOLLOWS_SHOWN);
  return <div className="grid min-w-0 grid-cols-1 gap-1" role="group" aria-label={label}>
    <p className="m-0 text-xs text-muted-foreground">{label} <span className="tabular-nums">{items.length}</span></p>
    <DividedList aria-label={`Follows: ${label}`}>
      {shown.map(record => <li key={record.fileId}>
        <ListRow singleLine icon={<BookMarked size={18} aria-hidden="true" />}
          title={displayTitle(record, "Document")} hint={`${displayTitle(record, "Document")}\n${record.path}`}
          onClick={() => onOpen(`guidance:${record.fileId}`)} />
      </li>)}
    </DividedList>
    {items.length > FOLLOWS_SHOWN && <Button variant="link" size="xs" className="justify-self-start px-0 text-muted-foreground" onClick={() => setAll(!all)}>
      {all ? "Show fewer" : `Show all ${items.length}`}
    </Button>}
  </div>;
}

/** Whether the viewer last left Follows open; closed by default and where storage is refused. */
const FOLLOWS_KEY = "studio-thread-follows-open";
function readFollowsOpen() { try { return window.localStorage.getItem(FOLLOWS_KEY) === "open"; } catch { return false; } }
function writeFollowsOpen(open: boolean) { try { window.localStorage.setItem(FOLLOWS_KEY, open ? "open" : "closed"); } catch { /* a convenience only */ } }

/** The members on the thread and the local sessions working on it, with Add person for a viewer who may add one. */
function ThreadPeople({ thread, adding, showHeading = true }: { thread: WorkThread; adding?: PeopleAdding; showHeading?: boolean }) {
  const [removing, setRemoving] = useState<string | null>(null);
  const listed = new Map((thread.members ?? []).map(member => [member.id, member]));
  async function remove(userId: string) {
    if (removing || !adding?.onRemove) return;
    setRemoving(userId);
    try { await adding.onRemove(userId); } finally { setRemoving(null); }
  }
  const people = involvedPeople(thread).map(person => {
    const member = listed.get(person.id);
    if (!adding?.onRemove || !member || member.role === "owner") return person;
    return { ...person, action: <Button type="button" size="sm" variant="ghost" disabled={!!removing}
      aria-label={`Remove ${member.name} from this thread`} title="Takes them off this list. A project member can still read the thread."
      onClick={() => void remove(member.id)}>
      <UserMinus size={14} aria-hidden="true" />{removing === member.id ? "Removing…" : "Remove"}
    </Button> };
  });
  const action = adding && <AddPersonAction members={thread.members} orgId={adding.orgId}
    onAdd={adding.onAdd} initiallyOpen={adding.initiallyOpen} compact={!showHeading} />;
  return showHeading ? <WorkGroup label="People" action={action}>
    <PeopleList people={people} />
  </WorkGroup> : <section className="min-w-0" aria-label="People">
    {action && <div className="flex justify-end">{action}</div>}
    <PeopleList people={people} />
  </section>;
}
