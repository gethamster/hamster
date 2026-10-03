import { useLayoutEffect, type ReactNode } from "react";
import "./page-shell.css";

export function usePageScrollReset(screenKey: string | boolean) {
  useLayoutEffect(() => {
    window.scrollTo({ top: 0, left: 0, behavior: "instant" });
  }, [screenKey]);
}

/** Owns page geometry so individual screens only lay out their contents. */
export function PageShell({
  screenKey,
  children,
}: {
  screenKey: string;
  children: ReactNode;
}) {
  usePageScrollReset(screenKey);

  return <main className="page-shell">{children}</main>;
}
