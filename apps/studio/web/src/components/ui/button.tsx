import { Button as ButtonPrimitive } from "@base-ui/react/button"
import { cva, type VariantProps } from "class-variance-authority"
import { cn } from "cn"

// Touch screens reach --target-min (44px on pointer: coarse) through a centered
// overlay, so icon buttons keep their visual size (as mcp-apps/view.css does for links).
// A button placed with `absolute` already anchors that overlay, and keeps its place.
export const touchTarget =
  "pointer-coarse:not-[.absolute]:relative pointer-coarse:after:absolute pointer-coarse:after:top-1/2 pointer-coarse:after:left-1/2 pointer-coarse:after:size-(--target-min) pointer-coarse:after:-translate-1/2"

const buttonVariants = cva(
  "group/button inline-flex shrink-0 items-center justify-center rounded-full border border-transparent bg-clip-padding text-sm font-medium whitespace-nowrap transition-colors outline-none select-none disabled:pointer-events-none disabled:opacity-50 aria-invalid:border-destructive dark:aria-invalid:border-destructive/50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  {
    variants: {
      // Keyboard focus repeats the hover fill; bordered and filled controls also take a stroke-strong border. No ring.
      variant: {
        default: "bg-primary text-primary-foreground hover:bg-action-hover focus-visible:bg-action-hover",
        outline:
          "border-border bg-surface-control hover:bg-hover-solid hover:text-foreground aria-expanded:bg-hover-solid aria-expanded:text-foreground focus-visible:border-stroke-strong focus-visible:bg-hover-solid dark:border-input dark:focus-visible:border-stroke-strong",
        secondary:
          "bg-secondary text-secondary-foreground hover:bg-hover-secondary aria-expanded:bg-secondary aria-expanded:text-secondary-foreground focus-visible:border-stroke-strong focus-visible:bg-hover-secondary",
        ghost:
          "hover:bg-hover hover:text-foreground aria-expanded:bg-hover aria-expanded:text-foreground focus-visible:bg-hover focus-visible:text-foreground",
        destructive:
          "bg-destructive-surface text-destructive hover:bg-hover-solid focus-visible:border-destructive/40 focus-visible:bg-hover-solid",
        link: "text-primary underline-offset-4 hover:underline focus-visible:underline",
        // A control floating over content (the conversation's Jump to latest): the popover surface with a strong
        // edge and a shadow, so it stands apart from the bubbles under it in light and dark.
        floating:
          "border-stroke-strong bg-popover text-popover-foreground shadow-md hover:bg-hover-solid focus-visible:bg-hover-solid",
      },
      // Heights are the --height-control* tokens (index.css), so a token change moves every button.
      size: {
        default:
          "h-(--height-control) gap-1.5 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2",
        xs: "h-(--height-control-xs) gap-1 px-2 text-xs has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 [&_svg:not([class*='size-'])]:size-3",
        sm: "h-(--height-control) gap-1 px-2.5 text-xs leading-4.5 has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 [&_svg:not([class*='size-'])]:size-3.5",
        lg: "h-(--height-control-lg) gap-1.5 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2",
        icon: `size-(--height-control) ${touchTarget}`,
        "icon-xs":
          `size-(--height-control-xs) [&_svg:not([class*='size-'])]:size-3 ${touchTarget}`,
        "icon-sm":
          `size-(--height-control-sm) ${touchTarget}`,
        "icon-lg": `size-(--height-control-lg) ${touchTarget}`,
        // A link or action inside running text: the text's own size, weight and line, no padding. Render it as a span
        // (`nativeButton={false} render={<span />}`): a <button> is always an inline block, so a long label would not wrap with the line.
        inline: "inline h-auto rounded-none border-0 p-0 align-baseline font-[inherit] text-[length:inherit] whitespace-normal",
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
