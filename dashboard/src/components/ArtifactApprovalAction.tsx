import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";

type Props = {
  members: { id: string; name: string }[];
  currentUserId: string;
  onRequest: (id: string) => void;
};

export function ArtifactApprovalAction({
  members, currentUserId, onRequest,
}: Props) {
  const [open, setOpen] = useState(false);
  const reviewers = members.filter((member) => member.id !== currentUserId);
  return (
    <div className="artifact-approval-action">
      <Popover.Root open={open} onOpenChange={setOpen}>
        <Popover.Trigger
          render={<Button type="button" size="sm" />}
          disabled={!reviewers.length}
          title={!reviewers.length ? "Add teammate to request approval" : undefined}
        >
          Request approval <ChevronDown size={14} aria-hidden="true" />
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Positioner sideOffset={6} align="end" className="artifact-approver-positioner">
            <Popover.Popup className="artifact-approver-popup">
              <div role="group" aria-label="Choose approver">
                {reviewers.map((member) => (
                  <Button key={member.id} type="button" variant="ghost"
                    className="artifact-approver-option"
                    onClick={() => { setOpen(false); onRequest(member.id); }}>
                    <span>{member.name}</span>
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
