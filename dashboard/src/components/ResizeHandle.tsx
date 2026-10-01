import type { ComponentProps } from "react";
import "./resize-handle.css";

type ResizeHandleProps = ComponentProps<"div"> & { active?: boolean };

/** Shared border grip; owners supply resize or collapse behavior. */
export function ResizeHandle({ active = false, className = "", ...props }: ResizeHandleProps) {
  return <div {...props} role="separator" tabIndex={0}
    data-active={active} className={`resize-handle ${className}`} />;
}
