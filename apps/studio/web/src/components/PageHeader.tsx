import type { ReactNode, Ref } from "react";
import { cn } from "cn";

/** The page's one heading row: an optional leading control, the title on one line, an optional count and accessory,
 * then the page's actions at the end; a subtitle and any children under it. The `page-*` classes are hooks for the
 * pane layout (reorderable-panels.css), not styles. */
export function PageHeader({
  title,
  titleAccessory,
  tabs,
  subtitle,
  count,
  actions,
  mutedActions = false,
  titleRef,
  leading,
  align = "start",
  children,
}: {
  leading?: ReactNode;
  align?: "start" | "center";
  title: string;
  titleAccessory?: ReactNode;
  tabs?: ReactNode;
  subtitle?: ReactNode;
  count?: number;
  actions?: ReactNode;
  mutedActions?: boolean;
  titleRef?: Ref<HTMLHeadingElement>;
  children?: ReactNode;
}) {
  return (
    <header className={cn("page-header mb-4", tabs && "@container/page-header")} data-align={align}>
      <div className="flex flex-wrap items-center justify-between gap-3 in-data-[panel-id=chat]:flex-nowrap @max-2xl/page-header:[reading-flow:flex-visual]">
        <div className={cn("page-heading flex min-w-0 items-center gap-3 has-[>.back-button-flush]:gap-1 [&>:not(h1)]:shrink-0", tabs ? "shrink-0" : "flex-1",
          align === "center" && "justify-center text-center")}>
          {leading}
          <h1 ref={titleRef} tabIndex={titleRef ? -1 : undefined} title={typeof title === "string" ? title : undefined}
            className="m-0 min-w-0 truncate font-heading text-title-compact font-semibold tracking-tight">
            {title}
          </h1>
          {count !== undefined && <span className="text-xs text-muted-foreground">{count}</span>}
          {titleAccessory}
        </div>
        {tabs && <div className="min-w-0 flex-1 pl-3 @max-2xl/page-header:order-last @max-2xl/page-header:basis-full @max-2xl/page-header:pl-0">{tabs}</div>}
        {actions && <div className="page-actions ml-auto flex shrink-0 items-center justify-end gap-0.5" data-muted={mutedActions}>{actions}</div>}
      </div>
      {subtitle && <div className="mt-2 text-sm text-muted-foreground">{subtitle}</div>}
      {children}
    </header>
  );
}
