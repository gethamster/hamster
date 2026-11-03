import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { overlayPositioning } from "./overlay";

type Props = {
  members: { id: string; name: string }[];
  currentUserId: string;
  onRequest: (id: string) => void;
  excludedReviewerIds?: string[];
  onAddReviewer: () => void;
};

export function ArtifactApprovalAction({
  members, currentUserId, onRequest, excludedReviewerIds = [], onAddReviewer,
}: Props) {
  const [open, setOpen] = useState(false);
  const reviewers = members.filter((member) => member.id !== currentUserId && !excludedReviewerIds.includes(member.id));
  return (
    <div className="artifact-approval-action">
      <Popover.Root open={open} onOpenChange={setOpen}>
        <Popover.Trigger
          render={<Button type="button" size="sm" />}
        >
          Request approval <ChevronDown size={14} aria-hidden="true" />
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Positioner {...overlayPositioning} align="end" className="artifact-approver-positioner">
            <Popover.Popup className="overlay-surface artifact-approver-popup">
              <div role="group" aria-label="Choose approver">
                {!reviewers.length && (
                  <Button type="button" variant="ghost" className="artifact-approver-option"
                    onClick={() => { setOpen(false); onAddReviewer(); }}>Add reviewer</Button>
                )}
                {reviewers.map((member) => (
                  <Button key={member.id} type="button" variant="ghost"
                    className="artifact-approver-option"
                    onClick={() => { setOpen(false); onRequest(member.id); }}>
                    <span className="overlay-item-label">{member.name}</span>
                  </Button>
                ))}
              </div>
            </Popover.Popup>
          </Popover.Positioner>
        </Popover.Portal>
      </Popover.Root>
    </div>
  );
}
