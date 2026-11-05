import { initials } from "../initials.mjs";
import "./person-avatar.css";

/** A person's round initials avatar beside their name. Decorative: the name next to it carries the meaning.
 * `className` sizes it (36px by default). */
export function PersonAvatar({ name, className }: { name: string; className?: string }) {
  return <span className={className ? `person-avatar ${className}` : "person-avatar"} aria-hidden="true">{initials(name)}</span>;
}
