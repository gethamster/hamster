import { Pin, PinOff } from "lucide-react";
import { Button } from "@/components/ui/button";
export type Section =
  "Threads" | "Prototypes" | "Approvals" | "Releases" | "Artifacts";
export type PinTarget = {
  section: Section;
  threadId: string;
  id: string;
  title: string;
};
export function PinButton({
  pinned,
  onClick,
}: {
  pinned: boolean;
  onClick: () => void;
}) {
  const Icon = pinned ? PinOff : Pin;
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Pin to menu"
      title={pinned ? "Unpin from menu" : "Pin to menu"}
      aria-pressed={pinned}
      onClick={onClick}
    >
      <Icon size={16} />
    </Button>
  );
}
