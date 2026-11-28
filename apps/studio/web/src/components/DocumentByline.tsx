import { knowledgeTypeLabel, standingLabel, waitingOnNames } from "../knowledge.mjs";
import { formatHistoryDate } from "../history-timeline.mjs";
import type { DocumentView } from "../knowledge-types";

/** Under a document's title, in place of its frontmatter, one line: its kind and who proposed it
 * when ("Decision · Proposed by Ana Ruiz · Nov 27th, 1:35PM"), then who a proposal waits on. Its
 * standing has its home in the pane's status footer, so a kind that is the same word is left out. */
export function DocumentByline({ type, standing, proposedBy, waitingOn, viewerId }: {
  type?: string | null;
  standing: string;
  proposedBy?: DocumentView["proposedBy"];
  waitingOn?: DocumentView["waitingOn"];
  /** The viewer, named "you" in Proposed by and Waiting on. */
  viewerId?: string;
}) {
  const waiting = standing === "proposed" ? waitingOnNames(waitingOn?.members, viewerId) : null;
  const when = proposedBy?.at ? formatHistoryDate(proposedBy.at) : "";
  const kind = knowledgeTypeLabel(type);
  const showKind = kind !== standingLabel(standing);
  const actor = viewerId && proposedBy?.actorId === viewerId ? "you" : proposedBy?.actor;
  if (!showKind && !actor && !waiting) return null;
  return <div className="mb-4 flex flex-wrap px-2 items-center gap-x-3 gap-y-1 text-sm text-muted-foreground" data-testid="document-byline">
    {(showKind || actor) && <span>{showKind && <span data-kind>{kind}</span>}{showKind && actor && " · "}{actor && <>Proposed by <span className="text-foreground">{actor}</span>{when && <> · <time className="whitespace-nowrap" dateTime={proposedBy?.at ?? undefined}>{when}</time></>}</>}</span>}
    {waiting && <span>Waiting on <span className="text-foreground">{waiting}</span></span>}
  </div>;
}
