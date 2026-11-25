import type { ComponentProps } from "react"
import { cn } from "cn"

/** A placeholder block with a soft shimmer (still under reduced motion). Size it to the content it stands for. */
function Skeleton({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="skeleton"
      aria-hidden="true"
      className={cn(
        "rounded-md bg-linear-to-r from-muted via-muted-foreground/15 to-muted bg-size-[200%_100%] animate-[tw-shimmer_1.6s_linear_infinite] motion-reduce:animate-none",
        className,
      )}
      {...props}
    />
  )
}

export { Skeleton }
