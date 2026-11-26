import { timestampBefore } from "../chat-timestamp.mjs";
import "../lifecycle-panel.css";

/**
 * iMessage-style time separator above a message; renders nothing within five minutes of the previous one.
 * `previousAt` is undefined for the first message and null when the previous message has no time.
 */
export function ChatTimestamp({ at, previousAt }: { at?: string; previousAt?: string | null }) {
  const label = at && previousAt !== null ? timestampBefore(at, previousAt) : null;
  return label ? <p className={CHAT_TIMESTAMP} role="separator"><time dateTime={at}>{label}</time></p> : null;
}

/** A time separator between messages: centred, small and muted, with no rule. */
export const CHAT_TIMESTAMP = "chat-timestamp mt-4 mb-2 text-center text-xs text-secondary-foreground";
