import type { ReactNode } from "react";
import { cn } from "cn";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";

/** A clickable list row (shadcn Item): icon, title, an optional subtitle and a trailing status. `subtitleLead` sits
 * before the subtitle's text, such as a person's avatar; `subtitleName` is what a screen reader says for the
 * subtitle when it differs from the text. `hint` is what hovering a single-line title shows instead of the title alone.
 * The `list-row*` classes are test hooks, not styles. */
export function ListRow({ icon, title, subtitle, subtitleLead, subtitleName, trailing, onClick, href, singleLine = false, hint }: {
  icon: ReactNode;
  title: string;
  subtitle?: string;
  subtitleLead?: ReactNode;
  subtitleName?: string;
  trailing?: ReactNode;
  onClick?: () => void;
  href?: string;
  singleLine?: boolean;
  hint?: string;
}) {
  return (
    <Item size="sm" className="list-row -mx-2 w-[calc(100%+--spacing(4))] rounded-md px-2 text-left in-[.divided-list-card]:mx-0 in-[.divided-list-card]:w-full hover:bg-hover-solid focus-visible:bg-hover-solid focus-visible:ring-0 max-sm:flex-wrap"
      render={href ? <a href={href} target={href.startsWith("#") ? undefined : "_blank"} rel={href.startsWith("#") ? undefined : "noreferrer"} /> : <button type="button" onClick={onClick} />}>
      <ItemMedia className="h-5 w-5 self-start text-muted-foreground">{icon}</ItemMedia>
      <ItemContent className="min-w-0 gap-0.5">
        <ItemTitle className={cn("list-row-title w-full", singleLine ? "block truncate" : "line-clamp-none wrap-anywhere")} title={singleLine ? hint ?? title : undefined} dir="auto">{title}</ItemTitle>
        {subtitle && <ItemDescription className={cn("list-row-subtitle min-w-0 truncate text-xs", (subtitleLead || subtitleName) && "flex items-center gap-1")} dir="auto" title={subtitle}>
          {subtitleLead}
          {subtitleLead || subtitleName ? <span className="min-w-0 truncate" aria-hidden={subtitleName ? true : undefined}>{subtitle}</span> : subtitle}
          {subtitleName && <span className="sr-only">{subtitleName}</span>}
        </ItemDescription>}
      </ItemContent>
      {trailing && <ItemActions className="list-row-trailing max-w-[35%] text-right text-xs text-muted-foreground max-sm:ml-7.5 max-sm:max-w-none max-sm:text-left">{trailing}</ItemActions>}
    </Item>
  );
}
