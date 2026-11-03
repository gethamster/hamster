import type { HTMLAttributes } from "react";
import "./divided-list.css";

/** `card` puts the list in a bordered, filled card with inset rows, as on Settings pages. */
export function DividedList({ as: Tag = "ul", divided = true, card = false, className = "", ...props }: HTMLAttributes<HTMLElement> & { as?: "ul" | "div"; divided?: boolean; card?: boolean }) {
  return <Tag {...props} className={`${divided ? "divided-list" : ""}${card ? " card-surface divided-list-card" : ""} ${className}`} />;
}
