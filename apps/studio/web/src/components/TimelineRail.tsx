import { Children, createContext, isValidElement, useContext, type HTMLAttributes, type ReactNode } from "react";
import { cn } from "cn";

/** Whether the rail continues above and below the current row's node. */
type Rail = { top: boolean; bottom: boolean; dates: boolean };
const RailContext = createContext<Rail>({ top: false, bottom: false, dates: false });

/** The rail position the current row is in: a fold's summary row reads it to join what it opens. */
export const useRail = () => useContext(RailContext);

/**
 * A run of timeline rows on one rail: each row's node joins the next with a hairline, like the tree guides of
 * Studio v1's lists. `top` and `bottom` continue the rail past the run's ends, for a fold's opened rows, which
 * hang off its summary row.
 */
export function TimelineRun({ children, top = false, bottom = false, dates = false, className, ...props }: {
  children: ReactNode; top?: boolean; bottom?: boolean;
  /** Align dates on their content width, sharing one rail position across all rows. */
  dates?: boolean;
} & HTMLAttributes<HTMLDivElement>) {
  const rows = Children.toArray(children).filter(isValidElement);
  if (!rows.length) return null;
  return <div {...props} className={cn("timeline-run", dates && "grid grid-cols-[max-content_1.5rem_minmax(0,1fr)] gap-x-3", className)}>
    {rows.map((row, index) => <RailContext.Provider key={row.key ?? index}
      value={{ top: index > 0 || top, bottom: index < rows.length - 1 || bottom, dates }}>{row}</RailContext.Provider>)}
  </div>;
}

/**
 * One row on the rail: a 24px round node with the row's icon in a fixed 24px column, the row's text beside it
 * on the node's centre line, and anything more (a quote, results, images) under the text. Every row has the same
 * type size, in two inks: `system` rows (folded runs, merges, results) read muted, people's words, proposals and
 * decisions in full ink, so what is collapsed reads quieter than what people did. `continues` keeps the rail
 * running below the node even at a run's end (an opened fold). The `timeline-event` class is a test hook.
 */
export function TimelineRow({ icon, date, system = false, milestone = false, continues = false, children, className, ...props }: {
  icon: ReactNode; system?: boolean; milestone?: boolean; continues?: boolean; children: ReactNode;
  /** A date in a TimelineRun with `dates`; empty on an undated row. */
  date?: ReactNode;
} & HTMLAttributes<HTMLDivElement>) {
  const rail = useRail();
  return <div {...props} data-milestone={milestone ? "true" : undefined} className={cn("timeline-event relative gap-3 text-sm", rail.dates ? "col-span-3 grid grid-cols-subgrid" : "flex", system && !milestone ? "text-muted-foreground" : "text-foreground", className)}>
    {rail.dates && <div className="pt-1.5 text-xs whitespace-nowrap text-muted-foreground tabular-nums">{date}</div>}
    <div className="relative flex w-6 shrink-0 justify-center" aria-hidden="true">
      {rail.top && <span className="absolute top-0 h-1 w-px bg-border" />}
      {(rail.bottom || continues) && <span className="absolute top-7 bottom-0 w-px bg-border" />}
      <span className={cn(
        "timeline-event-icon relative mt-1 grid size-6 place-items-center rounded-full border bg-background [&_svg]:size-3.5",
        milestone
          ? "border-stroke-strong bg-surface-panel text-foreground ring-2 ring-border"
          : system
            ? "border-border text-muted-foreground"
            : "border-border text-foreground",
      )}>{icon}</span>
    </div>
    <div className={cn("grid min-w-0 flex-1 grid-cols-1 content-start gap-1.5 pt-1.5", (rail.bottom || continues) && "pb-3")}>{children}</div>
  </div>;
}
