import { useState } from "react";
import { BookMarked, ChevronDown, Play, Rocket, UserMinus } from "lucide-react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { FOLLOWS_SHOWN, followGroups, followSummary, threadAreas } from "./follows.mjs";
import { Button } from "@/components/ui/button";
import type { TeamWorkActions } from "./TeamWorkActions";
import { ThreadArtifactList } from "./ThreadArtifactList";
import { AddPersonAction } from "./components/AddPersonAction";
import { DetailRow } from "./components/DetailRow";
import { ListRow } from "./components/ListRow";
import { DividedList } from "./components/DividedList";
import { ImageLightbox } from "./components/ImageLightbox";
import { PeopleList } from "./components/PeopleList";
import { WorkGroup } from "./components/WorkGroup";
import { displayTitle } from "./display-title.mjs";
import { formatHistoryDate } from "./history-timeline.mjs";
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
 * Everything the thread has, as one presentation: what it produced (Changes, then Artifacts), what shipped from it
 * (Releases, on their own card), its media, the accepted guidance it follows, and the people on it. The thread page
 * shows it in its side panel or mobile drawer, apart from the conversation. Compact previews may omit Media
 * and Follows. A group with nothing in it is left out.
 */
export function ThreadWork({ thread, actions, onOpenArtifact, onOpenGuidance, onOpenRelease, onStartDelivery, adding, panel = false, drawMedia, view = "all" }: {
  thread: WorkThread;
  actions: TeamWorkActions;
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
  return <div className="thread-work grid min-w-0 grid-cols-1 gap-8">
    {view !== "people" && <>
      <ThreadArtifactList thread={thread} actions={actions} onOpenArtifact={onOpenArtifact} onStartDelivery={onStartDelivery} showHeading={view === "all"} />
      <ThreadReleases thread={thread} onOpen={onOpenRelease} />
      {panel && <ThreadMedia thread={thread} draw={drawMedia} />}
      {panel && onOpenGuidance && <ThreadGuidance thread={thread} onOpen={onOpenGuidance} />}
    </>}
    {view !== "artifacts" && <ThreadPeople thread={thread} adding={adding} showHeading={view === "all"} />}
  </div>;
}

/** The versions released from the thread, newest first: shipped work, not something it produced. */
function ThreadReleases({ thread, onOpen }: { thread: WorkThread; onOpen?: () => void }) {
  const releases = [...(thread.records?.releases ?? [])].sort((a, b) => b.revision - a.revision);
  if (!releases.length) return null;
  return <WorkGroup label="Releases" tone="release">
    <DividedList aria-label="Releases">
      {releases.map(release => <DetailRow key={release.id}
        icon={<Rocket size={18} aria-hidden="true" />}
        title={`Version ${release.revision}`}
        meta={release.at ? <time dateTime={release.at}>{formatHistoryDate(release.at)}</time> : undefined}
        actions={onOpen && <Button variant="outline" size="sm" onClick={onOpen}>Open</Button>}
      />)}
    </DividedList>
  </WorkGroup>;
}

/** A media tile: a 4:3 crop of the capture's top in a hairline frame. */
const TILE = "relative block aspect-4/3 w-full overflow-hidden rounded-md border bg-muted p-0 hover:border-stroke-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong";
const TILE_IMAGE = "block size-full object-cover object-top";

/** The thread's images and videos as a grid of tiles, oldest first; an image opens full size, a video plays there. */
function ThreadMedia({ thread, draw = tile => tile }: { thread: WorkThread; draw?: (tile: MediaTileImage) => MediaTileImage }) {
  const [open, setOpen] = useState<MediaTileImage | null>(null);
  const tiles = (thread.media ?? []).map(item => mediaTile(item)?.image).filter((tile): tile is MediaTileImage => !!tile).map(draw);
  if (!tiles.length) return null;
  return <WorkGroup label="Media">
    <ul className="m-0 mt-3 grid list-none grid-cols-2 gap-x-3 gap-y-4 p-0 sm:grid-cols-[repeat(auto-fill,minmax(7.5rem,1fr))]" aria-label="Media">
      {tiles.map(tile => <li key={tile.key} className="grid min-w-0 gap-1.5">
        {tile.kind === "video"
          ? <a className={TILE} href={tile.src} target="_blank" rel="noopener noreferrer" aria-label={`Play ${tile.name}`}>
            {tile.poster ? <img className={TILE_IMAGE} src={tile.poster} alt="" loading="lazy" /> : <span className={TILE_IMAGE} />}
            <span className="absolute inset-0 grid place-items-center text-foreground">
              <Play className="box-content size-4 rounded-full bg-background/85 p-2" aria-hidden="true" />
            </span>
          </a>
          : <button type="button" className={`${TILE} cursor-zoom-in`} aria-label={`Open ${tile.name}`} onClick={() => setOpen(tile)}>
            <img className={TILE_IMAGE} src={tile.src} alt="" loading="lazy" />
          </button>}
        <span className="truncate text-xs text-secondary-foreground" dir="auto" title={tile.name}>{tile.name}</span>
      </li>)}
    </ul>
    <ImageLightbox image={open} onClose={() => setOpen(null)} />
  </WorkGroup>;
}

/** The accepted knowledge the thread follows and did not produce: one closed line that counts it ("Follows 7 decisions
 * and scopes"); opened, grouped by kind with the most relevant first and Show all for the rest. A document reads in
 * the side panel at the revision it follows. Opening the group is remembered with the panel's own state. */
function ThreadGuidance({ thread, onOpen }: { thread: WorkThread; onOpen: (id: string) => void }) {
  // What the thread produced itself is under Artifacts already.
  const own = new Set([...(thread.records?.artifacts ?? []).map(artifact => artifact.fileId), ...(thread.knowledgeProposals ?? []).map(proposal => proposal.fileId)]);
  const guidance = thread.projectId ? (thread.acceptedKnowledge ?? []).filter(record => !own.has(record.fileId)) : [];
  const [open, setOpen] = useState(() => readFollowsOpen());
  if (!guidance.length) return null;
  const context = { title: thread.title, areas: threadAreas((thread.records?.artifacts ?? []).map(artifact => artifact.content)) };
  const toggle = (next: boolean) => { setOpen(next); writeFollowsOpen(next); };
  return <section className="work-group min-w-0" aria-label="Follows">
    <Collapsible open={open} onOpenChange={toggle}>
      <CollapsibleTrigger className="group/follows flex min-h-(--height-control) w-full cursor-pointer items-center gap-3 rounded-none border-0 border-b bg-transparent p-0 pb-1 text-left outline-none hover:text-foreground focus-visible:text-foreground">
        <h3 className="m-0 text-label text-muted-foreground uppercase">Follows</h3>
        <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{followSummary(guidance)}</span>
        <ChevronDown aria-hidden="true" className="size-4 shrink-0 text-muted-foreground transition-transform group-data-[panel-open]/follows:rotate-180" />
      </CollapsibleTrigger>
      <CollapsibleContent className="grid grid-cols-1 gap-4 pt-3">
        {followGroups(guidance, context).map(group => <FollowGroup key={group.kind} label={group.label} items={group.items} onOpen={onOpen} />)}
      </CollapsibleContent>
    </Collapsible>
  </section>;
}

/** One kind of followed document: its label and count, the first few, then Show all. */
function FollowGroup({ label, items, onOpen }: { label: string; items: AcceptedKnowledge[]; onOpen: (id: string) => void }) {
  const [all, setAll] = useState(false);
  const shown = all ? items : items.slice(0, FOLLOWS_SHOWN);
  return <div className="grid min-w-0 grid-cols-1 gap-1" role="group" aria-label={label}>
    <h4 className="m-0 text-xs text-muted-foreground">{label} <span className="tabular-nums">{items.length}</span></h4>
    <DividedList as="div" divided={false} aria-label={`Follows: ${label}`}>
      {shown.map(record => <ListRow key={record.fileId} singleLine
        icon={<BookMarked size={16} aria-hidden="true" />}
        title={displayTitle(record, "Document")}
        subtitle={record.path}
        onClick={() => onOpen(`guidance:${record.fileId}`)}
      />)}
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
