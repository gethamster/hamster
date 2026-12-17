import { useState } from "react";
import { BookMarked, FileCode, Image, Play, Rocket, UserMinus } from "lucide-react";
import { relevantFollows, threadAreas } from "./follows.mjs";
import { Button } from "@/components/ui/button";
import { ThreadArtifactList } from "./ThreadArtifactList";
import { AddPersonAction } from "./components/AddPersonAction";
import { ListRow } from "./components/ListRow";
import { ImageLightbox } from "./components/ImageLightbox";
import { PeopleList } from "./components/PeopleList";
import { WorkGroup } from "./components/WorkGroup";
import { displayTitle } from "./display-title.mjs";
import { mediaTile, type MediaTileImage } from "./media-card.mjs";
import { involvedPeople } from "./thread-artifacts.mjs";
import type { ThreadDetail } from "./thread-shapes";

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
 * The thread's work in one compact list: what it produced (its changes, own documents, releases and media), then only
 * the few followed documents most relevant to it, not everything it follows. People have their own tab in the work
 * panel. The thread page shows it in its side panel or mobile drawer, apart from the conversation. Compact previews
 * may omit Media and followed documents.
 */
export function ThreadWork({ thread, onOpenArtifact, onOpenGuidance, onOpenRelease, onStartDelivery, adding, panel = false, drawMedia, view = "all", working = false }: {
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
  /** The thread's work is moving now, so its delivery sandbox's status shimmers. */
  working?: boolean;
}) {
  const own = new Set([...(thread.records?.artifacts ?? []).map(artifact => artifact.fileId), ...(thread.knowledgeProposals ?? []).map(proposal => proposal.fileId)]);
  const guidance = panel && onOpenGuidance && thread.projectId ? (thread.acceptedKnowledge ?? []).filter(record => !own.has(record.fileId)) : [];
  const context = { title: thread.title, areas: threadAreas((thread.records?.artifacts ?? []).map(artifact => artifact.content)) };
  const followed = relevantFollows(guidance, context);
  const releases = [...(thread.records?.releases ?? [])].sort((a, b) => b.revision - a.revision);
  const media = panel ? (thread.media ?? []).map(item => mediaTile(item)?.image).filter((tile): tile is MediaTileImage => !!tile).map(drawMedia ?? (tile => tile)) : [];
  return <div className="thread-work grid min-w-0 grid-cols-1 gap-4">
    {view !== "people" && <ThreadArtifactList thread={thread} onOpenArtifact={onOpenArtifact} onStartDelivery={onStartDelivery} working={working}
      hasRelated={!!(releases.length || media.length || followed.length)}>
      {releases.map(release => <li key={release.id}><ListRow icon={<Rocket size={18} aria-hidden="true" />}
        title={release.title || `Version ${release.revision}`} singleLine onClick={onOpenRelease} /></li>)}
      <ThreadMedia media={media} />
      {followed.map(record => <li key={record.fileId}>
        <ListRow singleLine icon={<BookMarked size={18} aria-hidden="true" />}
          title={displayTitle(record, "Document")} onClick={() => onOpenGuidance?.(`guidance:${record.fileId}`)} />
      </li>)}
    </ThreadArtifactList>}
    {view !== "artifacts" && <ThreadPeople thread={thread} adding={adding} showHeading={view === "all"} />}
  </div>;
}

/** Media uses the same rows; images and HTML pages open the shared viewer, videos their original file. */
function ThreadMedia({ media }: { media: MediaTileImage[] }) {
  const [open, setOpen] = useState<MediaTileImage | null>(null);
  return <>
    {media.map(tile => <li key={tile.key}><ListRow singleLine title={tile.name}
      icon={tile.kind === "video" ? <Play size={18} aria-hidden="true" /> : tile.kind === "html" ? <FileCode size={18} aria-hidden="true" /> : <Image size={18} aria-hidden="true" />}
      href={tile.kind === "video" ? tile.src : undefined}
      onClick={tile.kind !== "video" ? () => setOpen(tile) : undefined} /></li>)}
    <ImageLightbox image={open} onClose={() => setOpen(null)} />
  </>;
}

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
