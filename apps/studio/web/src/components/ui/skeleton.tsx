import type { ComponentProps } from "react"
import { cn } from "cn"

/** A placeholder block with the Hamster Studio shimmer: a soft band sweeping across (static under reduced motion). Size it to the content it stands for. */
function Skeleton({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="skeleton"
      aria-hidden="true"
      className={cn(
        "rounded-md bg-linear-to-r from-muted from-25% via-muted-foreground/10 via-50% to-muted to-75% bg-size-[200%_100%] animate-[skeleton-shimmer_1.5s_ease-in-out_infinite] motion-reduce:animate-none",
        className,
      )}
      {...props}
    />
  )
}

export { Skeleton }
