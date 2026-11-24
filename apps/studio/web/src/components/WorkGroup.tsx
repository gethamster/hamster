import type { ReactNode } from "react";
import { cn } from "cn";

/** One group of the thread's work (Changes, Artifacts, Releases, Media, People): a quiet label over its rows on a
 * hairline, with the group's one action at its end. `tone="release"` puts releases on their own card, apart from
 * what the thread produced. */
export function WorkGroup({ label, action, tone, children }: { label: string; action?: ReactNode; tone?: "release"; children: ReactNode }) {
  return <section className="work-group mt-8 min-w-0 first:mt-0" data-tone={tone} aria-label={label}>
    <header className={cn("flex min-h-(--height-control) items-center justify-between gap-3 [&>.panel-add-action]:m-0", tone !== "release" && "border-b pb-1")}>
      <h3 className="m-0 text-label text-muted-foreground uppercase">{label}</h3>
      {action}
    </header>
    <div className={cn(tone === "release" && "mt-3 rounded-lg border bg-surface-control px-4")}>{children}</div>
  </section>;
}
