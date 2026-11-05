/** fetch() rejected: the network dropped or Studio was unreachable. It is not an ApiError,
 * because the outcome of a mutation is unknown and pending operations must keep their identity. */
export class NetworkError extends Error {
  constructor(options) { super("You’re offline or Studio can’t be reached.", options); this.name = "NetworkError"; }
}

const transientStatuses = new Set([502, 503, 504]);
/** A failure that may pass on a second try: a dropped network or a gateway that gave up.
 * A 4xx or a 500 would fail the same way again, so pollers still show those. */
export function isTransientError(error) {
  return error instanceof NetworkError || transientStatuses.has(error?.status);
}
