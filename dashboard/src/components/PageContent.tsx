import type { ComponentPropsWithoutRef } from "react";
import "./page-content.css";

type PageContentProps = ComponentPropsWithoutRef<"section"> & {
  width?: "standard" | "wide" | "full";
  centered?: boolean;
};

export function PageContent({ width = "standard", centered = false, className = "", ...props }: PageContentProps) {
  return <section {...props} className={`page-content ${className}`} data-width={width} data-centered={centered || undefined} />;
}
