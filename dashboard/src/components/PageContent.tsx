import type { ComponentPropsWithoutRef } from "react";
import "./page-content.css";

type PageContentProps = ComponentPropsWithoutRef<"section"> & {
  width?: "standard" | "wide" | "full";
};

export function PageContent({ width = "standard", className = "", ...props }: PageContentProps) {
  return <section {...props} className={`page-content ${className}`} data-width={width} />;
}
