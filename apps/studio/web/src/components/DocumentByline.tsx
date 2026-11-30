import { documentThreads, knowledgeTypeLabel, standingLabel, waitingOnNames } from "../knowledge.mjs";
import { formatHistoryDate } from "../history-timeline.mjs";
import type { DocumentView } from "../knowledge-types";

/** Under a document's title, in place of its frontmatter, one line: its kind and who proposed it
 * when ("Decision · Proposed by Ana Ruiz · Nov 27th, 1:35PM"), who a proposal waits on, and the
 * threads it came from ("From thread: …", each a link) other than the one it is viewed in. Its standing has its home in the pane's
 * status footer, so a kind that is the same word is left out. */
export function DocumentByline({ type, standing, proposedBy, waitingOn, viewerId, threads }: {
  type?: string | null;
  standing: string;
  proposedBy?: DocumentView["proposedBy"];
  waitingOn?: DocumentView["waitingOn"];
  /** The viewer, named "you" in Proposed by and Waiting on. */
  viewerId?: string;
  /** The threads the document came from (proposed, revised or brought in), without the one it is viewed in. */
  threads?: DocumentView["threads"];
}) {
  const waiting = standing === "proposed" ? waitingOnNames(waitingOn?.members, viewerId) : null;
  const when = proposedBy?.at ? formatHistoryDate(proposedBy.at) : "";
  const kind = knowledgeTypeLabel(type);
  const showKind = kind !== standingLabel(standing);
  const actor = viewerId && proposedBy?.actorId === viewerId ? "you" : proposedBy?.actor;
  const from = documentThreads(threads);
  if (!showKind && !actor && !waiting && !from.length) return null;
  return <div className="mb-4 flex flex-wrap px-2 items-center gap-x-3 gap-y-1 text-sm text-muted-foreground" data-testid="document-byline">
    {(showKind || actor) && <span>{showKind && <span data-kind>{kind}</span>}{showKind && actor && " · "}{actor && <>Proposed by <span className="text-foreground">{actor}</span>{when && <> · <time className="whitespace-nowrap" dateTime={proposedBy?.at ?? undefined}>{when}</time></>}</>}</span>}
    {waiting && <span>Waiting on <span className="text-foreground">{waiting}</span></span>}
    {from.length > 0 && <span className="wrap-anywhere" data-testid="document-thread-link">{from.length === 1 ? "From thread" : "From threads"}:{" "}
      {from.map((thread, index) => <span key={thread.threadId}>{index > 0 && ", "}
        <a href={thread.href} className="text-foreground underline decoration-muted-foreground/50 underline-offset-2 hover:decoration-foreground">{thread.title}</a>
        {thread.note && ` (${thread.note})`}</span>)}
    </span>}
  </div>;
}
