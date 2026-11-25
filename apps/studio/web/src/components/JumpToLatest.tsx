import { ArrowDown } from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";

/**
 * The floating way back to a conversation's latest, shown once the reader scrolls away from the
 * bottom, centred over the conversation. With `unseen` it says that something new arrived. Place it
 * inside a `relative` box over the scroller; while hidden it takes no clicks and no focus.
 */
export function JumpToLatest({
  visible,
  unseen,
  onJump,
}: {
  visible: boolean;
  unseen: boolean;
  onJump: () => void;
}) {
  return (
    <div className="pointer-events-none absolute inset-x-0 bottom-3 z-10 flex justify-center px-4">
      <Button
        variant="floating"
        size={unseen ? "sm" : "icon"}
        aria-label={unseen ? "New activity. Jump to latest" : "Jump to latest"}
        title="Jump to latest"
        aria-hidden={!visible}
        tabIndex={visible ? undefined : -1}
        onClick={onJump}
        className={cn(
          "jump-to-latest transition-[opacity,translate,scale] duration-150 ease-out",
          visible ? "pointer-events-auto translate-y-0 scale-100 opacity-100" : "translate-y-2 scale-95 opacity-0",
        )}
      >
        {unseen && <span className="size-2 rounded-full bg-primary" aria-hidden="true" />}
        {unseen && "New activity"}
        <ArrowDown aria-hidden="true" />
      </Button>
    </div>
  );
}
