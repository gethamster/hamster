import type { ReactNode } from "react";
import { cn } from "cn";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";

/** A list row that is not itself clickable, for content with its own actions (shadcn Item); avoids nested buttons.
 * `panel` opens below the row across the content and action columns, for a row's expanded task. */
export function DetailRow({ icon, title, meta, actions, children, panel, truncateTitle = false }: {
  icon?: ReactNode; title: ReactNode; meta?: ReactNode; actions?: ReactNode; children?: ReactNode; panel?: ReactNode; truncateTitle?: boolean;
}) {
  const hasIcon = Boolean(icon);
  const hasDetails = Boolean(meta || children);
  return <Item size="sm" role="listitem" render={<li />} className={cn("detail-row @container gap-y-2 rounded-none p-2", hasDetails ? "items-start" : "items-center")}>
    {hasIcon && <ItemMedia className="h-5 w-5 text-muted-foreground">{icon}</ItemMedia>}
    <ItemContent className="min-w-0 basis-0">
      <ItemTitle className={truncateTitle ? "list-row-title block w-full truncate" : "list-row-title line-clamp-none w-full wrap-anywhere"} title={truncateTitle && typeof title === "string" ? title : undefined}>{title}</ItemTitle>
      {meta && <ItemDescription className="list-row-subtitle line-clamp-none text-xs wrap-anywhere">{meta}</ItemDescription>}
      {children && <div className="mt-2 grid gap-3 [&_p]:m-0 [&_p]:wrap-anywhere">{children}</div>}
    </ItemContent>
    {actions && <ItemActions className={cn("flex-wrap justify-end @max-xl:basis-full @max-xl:justify-start", hasIcon && "@max-xl:pl-7.5")}>{actions}</ItemActions>}
    {panel && <div className={cn("basis-full @max-xl:pl-0", hasIcon && "pl-7.5")}><div className="rounded-lg border bg-surface-control p-4 has-data-[tone=destructive]:border-destructive/40">{panel}</div></div>}
  </Item>;
}
