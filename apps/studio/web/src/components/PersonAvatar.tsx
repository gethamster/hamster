import { cn } from "cn";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { initials } from "../initials.mjs";

/** A person's round initials avatar beside their name (shadcn Avatar). Decorative: the name next to it carries the
 * meaning. `size` follows the Avatar's sizes; `className` adds a caller's hook. */
export function PersonAvatar({ name, size = "lg", className }: { name: string; size?: "sm" | "default" | "lg"; className?: string }) {
  return <Avatar size={size} aria-hidden="true" className={cn("person-avatar after:border-0", className)}>
    <AvatarFallback className="bg-hover-solid text-xs font-medium text-secondary-foreground">{initials(name)}</AvatarFallback>
  </Avatar>;
}
