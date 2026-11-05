import { useEffect, useState, type ComponentProps } from "react";

/**
 * A polite live region (role="status") that exists before its text. A status mounted together with
 * its text is not announced reliably, so this region renders empty for two frames, until the
 * accessibility tree has it, then shows its children; later changes swap in place. Errors go in a
 * separate role="alert" element rather than switching this one's role.
 */
export function StatusRegion({ children, ...props }: Omit<ComponentProps<"div">, "role">) {
  const [ready, setReady] = useState(false);
  useEffect(() => {
    let frame = requestAnimationFrame(() => { frame = requestAnimationFrame(() => setReady(true)); });
    return () => cancelAnimationFrame(frame);
  }, []);
  return <div role="status" {...props}>{ready && children}</div>;
}
