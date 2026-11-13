/** A turn the agent accepted and then could not finish: one muted line after the last message, in
 * the conversation, until the next turn starts. The composer stays free; it is the retry. */
export function FailedTurn({ message }: { message: string }) {
  return message ? <p className="failed-turn" role="alert">{message}</p> : null;
}
