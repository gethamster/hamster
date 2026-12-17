import { failureParts } from "../agent-delivery.mjs";

/** A turn the agent accepted and then could not finish: one muted line after the last message, in
 * the conversation, until the next turn starts. The composer stays free; it is the retry. A step
 * the sentence names in Settings is a link there. */
export function FailedTurn({ message }: { message: string }) {
  if (!message) return null;
  return (
    <p className="failed-turn mt-2 mb-3 text-xs text-muted-foreground" role="alert">
      {failureParts(message).map((part, index) => part.href
        ? <a key={index} href={part.href} className="underline underline-offset-4 hover:text-foreground">{part.text}</a>
        : part.text)}
    </p>
  );
}
