import type { ComponentPropsWithoutRef } from "react";
import "./page-content.css";

type PageContentProps = ComponentPropsWithoutRef<"section"> & {
  align?: "center" | "start";
  width?: "standard" | "wide" | "full" | "conversation";
  centered?: boolean;
  /** Fill the available page or pane, so empty content uses the same layout as populated content. */
  fill?: boolean;
  spacing?: "default" | "responsive";
};

export function PageContent({ width = "standard", align = "center", spacing = "default", centered = false, fill = false, className = "", ...props }: PageContentProps) {
  return <section {...props} className={`page-content ${className}`} data-align={align} data-width={width} data-spacing={spacing} data-centered={centered || undefined} data-fill={fill || undefined} />;
}
