import { Popover } from "@base-ui/react/popover";
import { useState } from "react";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";

type Props = {
  members: { id: string; name: string }[];
  approver: string;
  onApproverChange: (id: string) => void;
  onRequest?: () => void;
  form?: string;
};

export function ArtifactApprovalAction({
  members, approver, onApproverChange, onRequest, form,
}: Props) {
  const [open, setOpen] = useState(false);
  const reviewer = members.find((member) => member.id === approver)?.name;
  return (
    <div className="artifact-approval-action">
      <Button size="sm" type={form ? "submit" : "button"} form={form} onClick={onRequest}>
        Request approval
      </Button>
      <Popover.Root open={open} onOpenChange={setOpen}>
        <Popover.Trigger render={<Button type="button" variant="ghost" size="icon-sm" />} aria-label={`Choose approver, currently ${reviewer}`}>
          <ChevronDown size={14} />
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Positioner sideOffset={6} align="end" className="artifact-approver-positioner">
            <Popover.Popup className="artifact-approver-popup">
              <div role="group" aria-label="Choose approver">
                {members.map((member) => (
                  <Button key={member.id} type="button" variant="ghost"
                    className="artifact-approver-option"
                    aria-pressed={member.id === approver}
                    onClick={() => { onApproverChange(member.id); setOpen(false); }}>
                    <span>{member.name}</span>
                    {member.id === approver && <Check size={14} aria-hidden="true" />}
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
