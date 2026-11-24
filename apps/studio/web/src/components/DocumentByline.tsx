import { Badge } from "./ui/badge";
import { kindAndStanding } from "../knowledge.mjs";
import { formatHistoryDate } from "../history-timeline.mjs";
import type { DocumentView } from "../knowledge-types";

/** Under a document's title, in place of its frontmatter: its kind and standing as one badge
 * ("Decision · Proposed"), who proposed it, and who a proposal waits on. */
export function DocumentByline({ type, standing, proposedBy, waitingOn }: {
  type?: string | null;
  standing: string;
  proposedBy?: DocumentView["proposedBy"];
  waitingOn?: DocumentView["waitingOn"];
}) {
  const waiting = standing === "proposed" ? waitingOn?.members.map(member => member.name).filter(Boolean) ?? [] : [];
  const when = proposedBy?.at ? formatHistoryDate(proposedBy.at) : "";
  return <div className="mb-4 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground" data-testid="document-byline">
    <Badge variant="outline" data-standing={standing}>{kindAndStanding(type, standing)}</Badge>
    {proposedBy?.actor && <span>Proposed by <span className="text-foreground">{proposedBy.actor}</span>{when && <> · <time dateTime={proposedBy.at ?? undefined}>{when}</time></>}</span>}
    {waiting.length > 0 && <span>Waiting on <span className="text-foreground">{waiting.join(", ")}</span></span>}
  </div>;
}
