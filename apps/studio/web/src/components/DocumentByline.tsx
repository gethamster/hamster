import { knowledgeTypeLabel, waitingOnNames } from "../knowledge.mjs";
import { formatHistoryDate } from "../history-timeline.mjs";
import type { DocumentView } from "../knowledge-types";

/** Under a document's title, in place of its frontmatter, one line: its kind and who proposed it
 * when ("Decision · Proposed by Ana Ruiz · Nov 27th, 1:35PM"), then who a proposal waits on. Its
 * standing has its home in the pane's status footer. */
export function DocumentByline({ type, standing, proposedBy, waitingOn, viewerId }: {
  type?: string | null;
  standing: string;
  proposedBy?: DocumentView["proposedBy"];
  waitingOn?: DocumentView["waitingOn"];
  /** The viewer, named "you" in Waiting on. */
  viewerId?: string;
}) {
  const waiting = standing === "proposed" ? waitingOnNames(waitingOn?.members, viewerId) : null;
  const when = proposedBy?.at ? formatHistoryDate(proposedBy.at) : "";
  return <div className="mb-4 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground" data-testid="document-byline">
    <span><span data-kind>{knowledgeTypeLabel(type)}</span>{proposedBy?.actor && <> · Proposed by <span className="text-foreground">{proposedBy.actor}</span>{when && <> · <time dateTime={proposedBy.at ?? undefined}>{when}</time></>}</>}</span>
    {waiting && <span>Waiting on <span className="text-foreground">{waiting}</span></span>}
  </div>;
}
