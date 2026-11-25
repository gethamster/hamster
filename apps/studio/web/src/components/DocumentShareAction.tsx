import { Share2 } from "lucide-react";
import { post, operationId } from "../api";
import { shareWords } from "../knowledge.mjs";
import { userMessage } from "../api-errors.mjs";
import { toast } from "./ui/sonner";
import { PeoplePickerAction } from "./PeoplePickerAction";
import type { SharedWith } from "../knowledge-types";

/** Share: one button with a search over the project's people; picking someone shares the document
 * with them. On a proposal that asks them to review or decide, otherwise it only tells them. */
export function DocumentShareAction({ projectId, documentId, orgId, standing, currentUserId, sharedWith, onShared }: {
  projectId: string;
  documentId: string;
  orgId: string;
  standing: string;
  currentUserId: string;
  sharedWith: SharedWith[];
  onShared: (sharedWith: SharedWith[]) => void;
}) {
  const proposal = standing === "proposed";
  return <PeoplePickerAction variant="outline" trigger={<><Share2 size={14} aria-hidden="true" /><span className="@max-lg/document-toolbar:sr-only">Share</span></>}
    popupLabel={proposal ? "Ask someone to review" : "Share with someone"} searchLabel="Search people…"
    hint={shareWords(standing, "").hint} orgId={orgId} exclude={[currentUserId]}
    marked={sharedWith.filter(person => person.review || !proposal).map(person => ({ id: person.memberId }))}
    markLabel={shareWords(standing, "").mark}
    onPick={async (memberId, name) => {
      try {
        const result = await post<{ sharedWith: SharedWith[] }>(
          `/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/documents/${encodeURIComponent(documentId)}/shares`,
          { operationId: operationId(), memberId },
        );
        onShared(result.sharedWith ?? []);
        toast.success(shareWords(standing, name).done, { id: "document:share" });
        return true;
      } catch (error) {
        toast.error(userMessage(error, "The document was not shared. Try again."), { id: "document:share" });
        return false;
      }
    }} />;
}
