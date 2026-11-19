import type { ReactNode, Ref, RefObject } from "react";
import { Popover } from "@base-ui/react/popover";
import { overlayPositioning } from "./overlay";
import "./overlay.css";

/**
 * A destructive confirmation (a `ConfirmInline`) in the app's popover surface, opened by a
 * button that is not a `Popover.Trigger`: the button keeps its own identity (the
 * composer's send button turns into stop and back). Escape and an outside press close it, focus
 * returns to the button unless the person had already moved it elsewhere (typing in the draft
 * closes the composer's confirmation and keeps focus there), and the confirmation focuses its own
 * safe choice. Give the button `confirmButtonProps`.
 */
export function ConfirmPopover({ button, anchor, open, onOpenChange, label, side, align, popupRef, children }: {
  button: RefObject<HTMLButtonElement | null>;
  /** Where the popover is placed; the button by default. */
  anchor?: () => Element | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  label: string;
  side: "top" | "bottom";
  align: "start" | "end";
  /** The open popup, for a caller that measures it. */
  popupRef?: Ref<HTMLDivElement>;
  children: ReactNode;
}) {
  return <Popover.Root open={open} onOpenChange={(next, details) => {
    // Pressing the button, which is not the trigger, must not close and reopen the popover.
    if (!next && details.reason === "outside-press" && details.event.target instanceof Node && button.current?.contains(details.event.target)) return;
    onOpenChange(next);
  }}>
    <Popover.Portal>
      <Popover.Positioner anchor={anchor ?? button} side={side} align={align} {...overlayPositioning} className="action-menu-positioner">
        <Popover.Popup ref={popupRef} className="overlay-surface confirm-popover" aria-label={label} initialFocus={false} finalFocus={() => {
          const active = document.activeElement;
          return !active || active === document.body || active.closest(".confirm-popover") ? button.current : false;
        }}>
          {children}
        </Popover.Popup>
      </Popover.Positioner>
    </Popover.Portal>
  </Popover.Root>;
}

/** The opening button's state and press handling for a `ConfirmPopover`. */
export function confirmButtonProps(open: boolean, onOpen: () => void) {
  return {
    "aria-haspopup": "dialog" as const,
    "aria-expanded": open,
    onClick: onOpen,
    // Pressing the button again keeps focus in the open confirmation instead of moving it out (which would close it).
    onMouseDown: open ? (event: { preventDefault: () => void }) => event.preventDefault() : undefined,
  };
}
