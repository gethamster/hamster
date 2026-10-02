import type { HTMLAttributes } from "react";
import "./divided-list.css";

export function DividedList({ as: Tag = "ul", divided = true, className = "", ...props }: HTMLAttributes<HTMLElement> & { as?: "ul" | "div"; divided?: boolean }) {
  return <Tag {...props} className={`${divided ? "divided-list" : ""} ${className}`} />;
}
