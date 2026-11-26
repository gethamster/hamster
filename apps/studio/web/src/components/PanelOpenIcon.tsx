import { createLucideIcon } from "lucide-react";

/** An outlined panel with its inset right-side handle. */
export const PanelOpenIcon = createLucideIcon({
  name: "panel-open",
  size: 24,
  node: [
    ["rect", { x: "3", y: "5", width: "18", height: "14", rx: "2", key: "panel" }],
    ["path", { d: "M17 9v6", key: "handle" }],
  ],
});
