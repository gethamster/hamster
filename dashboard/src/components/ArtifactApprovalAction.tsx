import { Popover } from "@base-ui/react/popover";
import { ChevronDown } from "lucide-react";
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
  const reviewer = members.find((member) => member.id === approver)?.name;
  return (
    <div className="artifact-approval-action">
      <Button size="sm" type={form ? "submit" : "button"} form={form} onClick={onRequest}>
        Request approval
      </Button>
      <Popover.Root>
        <Popover.Trigger render={<Button size="icon-sm" />} aria-label={`Choose approver, currently ${reviewer}`}>
          <ChevronDown size={14} />
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Positioner sideOffset={6} align="end" className="artifact-approver-positioner">
            <Popover.Popup className="artifact-approver-popup">
              <label>
                Approver
                <select aria-label="Approver" value={approver} onChange={(event) => onApproverChange(event.target.value)}>
                  {members.map((member) => <option key={member.id} value={member.id}>{member.name}</option>)}
                </select>
              </label>
            </Popover.Popup>
          </Popover.Positioner>
        </Popover.Portal>
      </Popover.Root>
    </div>
  );
}
