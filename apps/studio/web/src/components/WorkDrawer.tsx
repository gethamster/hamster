import type { ComponentProps, ReactNode } from "react";
import { PageContent } from "./PageContent";
import "./reorderable-panels.css";
import { Sheet, SheetContent, SheetTitle } from "./ui/sheet";

type FocusProps = Pick<ComponentProps<typeof SheetContent>, "initialFocus" | "finalFocus">;

/** Mobile work shares an inset frame below navigation, with its content's own toolbar and focus handling. */
export function WorkDrawer({ open, onOpenChange, title, children, initialFocus, finalFocus }: FocusProps & {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  children: ReactNode;
}) {
  return <Sheet open={open} onOpenChange={onOpenChange}>
    <SheetContent showCloseButton={false} initialFocus={initialFocus} finalFocus={finalFocus} aria-describedby={undefined}
      className="work-drawer gap-0" overlayClassName="work-drawer-backdrop">
      <SheetTitle className="sr-only">{title}</SheetTitle>
      <PageContent fill width="full" className="pane-content workspace-panes work-drawer-content">
        {children}
      </PageContent>
    </SheetContent>
  </Sheet>;
}
