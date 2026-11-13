import { useState, type ComponentProps } from "react";
import { useMountEffect } from "../hooks/useMountEffect";

type StatusRegionProps =
  | (Omit<ComponentProps<"div">, "role"> & { inline?: false })
  | (Omit<ComponentProps<"span">, "role"> & { inline: true });

/**
 * A polite live region (role="status") that exists before its text. A status mounted together with
 * its text is not announced reliably, so this region renders empty for two frames, until the
 * accessibility tree has it, then shows its children; later changes swap in place. Errors go in a
 * separate role="alert" element rather than switching this one's role.
 */
export function StatusRegion(props: StatusRegionProps) {
  const [ready, setReady] = useState(false);
  useMountEffect(() => {
    let frame = requestAnimationFrame(() => { frame = requestAnimationFrame(() => setReady(true)); });
    return () => cancelAnimationFrame(frame);
  });
  if (props.inline) {
    const { inline, children, ...attributes } = props;
    return <span role="status" {...attributes}>{ready && children}</span>;
  }
  const { inline, children, ...attributes } = props;
  return <div role="status" {...attributes}>{ready && children}</div>;
}
