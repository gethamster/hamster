import type { HTMLAttributes } from "react";
import "./divided-list.css";

export function DividedList({ as: Tag = "ul", className = "", ...props }: HTMLAttributes<HTMLElement> & { as?: "ul" | "div" }) {
  return <Tag {...props} className={`divided-list ${className}`} />;
}
