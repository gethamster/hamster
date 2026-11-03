/** Forwarded messages and assistant turns start their own author group. */
export function sameMessageAuthor(previous, current) {
  return !!previous && previous.author === current.author
    && previous.sourceId === current.sourceId
    && previous.destinationId === current.destinationId
    && !!previous.assistant === !!current.assistant;
}
