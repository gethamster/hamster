import { Button as ButtonPrimitive } from "@base-ui/react/button"
import { cva, type VariantProps } from "class-variance-authority"
import { cn } from "cn"

const buttonVariants = cva(
  "group/button inline-flex shrink-0 items-center justify-center rounded-full border border-transparent bg-clip-padding text-sm font-medium whitespace-nowrap transition-colors outline-none select-none disabled:pointer-events-none disabled:opacity-50 aria-invalid:border-destructive dark:aria-invalid:border-destructive/50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  {
    variants: {
      // Keyboard focus repeats the hover fill; bordered and filled controls also take a stroke-strong border. No ring.
      variant: {
        default: "bg-primary text-primary-foreground hover:bg-[var(--action-hover)] focus-visible:bg-[var(--action-hover)]",
        outline:
          "border-border bg-[var(--surface-control)] hover:bg-hover-solid hover:text-foreground aria-expanded:bg-hover-solid aria-expanded:text-foreground focus-visible:border-[var(--stroke-strong)] focus-visible:bg-hover-solid dark:border-input dark:focus-visible:border-[var(--stroke-strong)]",
        secondary:
          "bg-secondary text-secondary-foreground hover:bg-hover-secondary aria-expanded:bg-secondary aria-expanded:text-secondary-foreground focus-visible:border-[var(--stroke-strong)] focus-visible:bg-hover-secondary",
        ghost:
          "hover:bg-hover hover:text-foreground aria-expanded:bg-hover aria-expanded:text-foreground focus-visible:bg-hover focus-visible:text-foreground",
        destructive:
          "bg-[var(--destructive-surface)] text-destructive hover:bg-[var(--hover-solid)] focus-visible:border-destructive/40 focus-visible:bg-[var(--hover-solid)]",
        link: "text-primary underline-offset-4 hover:underline focus-visible:underline",
      },
      // Heights are the --height-control* tokens (index.css), so a token change moves every button.
      size: {
        default:
          "h-(--height-control) gap-1.5 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2",
        xs: "h-(--height-control-xs) gap-1 px-2 text-xs has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 [&_svg:not([class*='size-'])]:size-3",
        sm: "h-(--height-control) gap-1 px-2.5 text-xs leading-[18px] has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 [&_svg:not([class*='size-'])]:size-3.5",
        lg: "h-(--height-control-lg) gap-1.5 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2",
        icon: "size-(--height-control)",
        "icon-xs":
          "size-(--height-control-xs) [&_svg:not([class*='size-'])]:size-3",
        "icon-sm":
          "size-(--height-control-sm)",
        "icon-lg": "size-(--height-control-lg)",
      },
    },
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  }
)

function Button({
  className,
  variant = "default",
  size = "default",
  ...props
}: ButtonPrimitive.Props & VariantProps<typeof buttonVariants>) {
  return (
    <ButtonPrimitive
      data-slot="button"
      className={cn(buttonVariants({ variant, size, className }))}
      {...props}
    />
  )
}

export { Button, buttonVariants }
