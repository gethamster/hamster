import type { ReactNode } from "react";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";

/** A list row that is not itself clickable, for content with its own actions (shadcn Item); avoids nested buttons.
 * `panel` opens below the row across the content and action columns, for a row's expanded task. */
export function DetailRow({ icon, title, meta, actions, children, panel, truncateTitle = false }: {
  icon: ReactNode; title: ReactNode; meta?: ReactNode; actions?: ReactNode; children?: ReactNode; panel?: ReactNode; truncateTitle?: boolean;
}) {
  return <Item size="sm" role="listitem" render={<li />} className="detail-row @container items-start gap-y-2 rounded-none p-2">
    <ItemMedia className="h-5 w-5 text-muted-foreground">{icon}</ItemMedia>
    <ItemContent className="min-w-0 basis-0">
      <ItemTitle className={truncateTitle ? "list-row-title block w-full truncate" : "list-row-title line-clamp-none w-full wrap-anywhere"} title={truncateTitle && typeof title === "string" ? title : undefined}>{title}</ItemTitle>
      {meta && <ItemDescription className="list-row-subtitle line-clamp-none text-xs wrap-anywhere">{meta}</ItemDescription>}
      {children && <div className="mt-2 grid gap-3 [&_p]:m-0 [&_p]:wrap-anywhere">{children}</div>}
    </ItemContent>
    {actions && <ItemActions className="flex-wrap justify-end @max-xl:basis-full @max-xl:justify-start @max-xl:pl-7.5">{actions}</ItemActions>}
    {panel && <div className="basis-full pl-7.5 @max-xl:pl-0"><div className="rounded-lg border bg-surface-control p-4 has-data-[tone=destructive]:border-destructive/40">{panel}</div></div>}
  </Item>;
}
