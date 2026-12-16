import * as React from "react"
import { ChevronDown } from "lucide-react"
import { cn } from "cn"

type NativeSelectProps = Omit<React.ComponentProps<"select">, "size"> & {
  size?: "default" | "sm"
  wrapperClassName?: string
}

function NativeSelect({
  className,
  wrapperClassName,
  size = "default",
  ...props
}: NativeSelectProps) {
  return (
    <div
      data-slot="native-select-wrapper"
      className={cn(
        "group/native-select relative inline-flex w-fit max-w-full items-center has-[select:disabled]:opacity-50",
        wrapperClassName
      )}
    >
      <select
        data-slot="native-select"
        data-size={size}
        className={cn(
          "h-(--height-control-lg) w-full min-w-0 appearance-none truncate rounded-lg border border-input bg-surface-control py-1 pl-3 pr-9 text-sm text-foreground transition-colors outline-none hover:border-stroke-hover focus-visible:border-stroke-strong focus-visible:bg-hover disabled:pointer-events-none disabled:cursor-not-allowed aria-invalid:border-destructive data-[size=sm]:h-(--height-control)",
          className
        )}
        {...props}
      />
      <ChevronDown
        aria-hidden="true"
        data-slot="native-select-icon"
        className="pointer-events-none absolute top-1/2 right-3 size-3.5 -translate-y-1/2 text-muted-foreground select-none"
      />
    </div>
  )
}

export { NativeSelect, type NativeSelectProps }
