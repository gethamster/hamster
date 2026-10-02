import type { ComponentPropsWithoutRef } from "react";
import "./compact-controls.css";

export function InlineForm({ className = "", ...props }: ComponentPropsWithoutRef<"form">) {
  return <form {...props} className={`inline-form compact-controls ${className}`} />;
}
