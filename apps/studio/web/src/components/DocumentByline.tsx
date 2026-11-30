import { knowledgeTypeLabel, standingLabel, waitingOnNames } from "../knowledge.mjs";
import { formatHistoryDate } from "../history-timeline.mjs";
import type { DocumentView } from "../knowledge-types";

/** Under a document's title, in place of its frontmatter, one line: its kind and who proposed it
 * when ("Decision · Proposed by Ana Ruiz · Nov 27th, 1:35PM"), who a proposal waits on, and the
 * thread it belongs to when viewed outside that thread. Its standing has its home in the pane's
 * status footer, so a kind that is the same word is left out. */
export function DocumentByline({ type, standing, proposedBy, waitingOn, viewerId, thread }: {
  type?: string | null;
  standing: string;
  proposedBy?: DocumentView["proposedBy"];
  waitingOn?: DocumentView["waitingOn"];
  /** The viewer, named "you" in Proposed by and Waiting on. */
  viewerId?: string;
  /** The thread this document belongs to, shown as a link when viewing outside that thread. */
  thread?: { id: string; title: string } | null;
}) {
  const waiting = standing === "proposed" ? waitingOnNames(waitingOn?.members, viewerId) : null;
  const when = proposedBy?.at ? formatHistoryDate(proposedBy.at) : "";
  const kind = knowledgeTypeLabel(type);
  const showKind = kind !== standingLabel(standing);
  const actor = viewerId && proposedBy?.actorId === viewerId ? "you" : proposedBy?.actor;
  const threadTitle = thread?.title?.trim() || "";
  if (!showKind && !actor && !waiting && !threadTitle) return null;
  return <div className="mb-4 flex flex-wrap px-2 items-center gap-x-3 gap-y-1 text-sm text-muted-foreground" data-testid="document-byline">
    {(showKind || actor) && <span>{showKind && <span data-kind>{kind}</span>}{showKind && actor && " · "}{actor && <>Proposed by <span className="text-foreground">{actor}</span>{when && <> · <time className="whitespace-nowrap" dateTime={proposedBy?.at ?? undefined}>{when}</time></>}</>}</span>}
    {waiting && <span>Waiting on <span className="text-foreground">{waiting}</span></span>}
    {thread && threadTitle && <span data-testid="document-thread-link">Thread: <a href={`#thread=${encodeURIComponent(thread.id)}`} className="text-foreground underline decoration-muted-foreground/50 underline-offset-2 hover:decoration-foreground">{threadTitle}</a></span>}
  </div>;
}
