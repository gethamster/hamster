/** fetch() rejected: the network dropped or Studio was unreachable. It is not an ApiError,
 * because the outcome of a mutation is unknown and pending operations must keep their identity. */
export class NetworkError extends Error {
  constructor(options) { super("You’re offline or Studio can’t be reached. Check your connection, then try again.", options); this.name = "NetworkError"; }
}

const transientStatuses = new Set([502, 503, 504]);
/** A failure that may pass on a second try: a dropped network or a gateway that gave up.
 * A 4xx or a 500 would fail the same way again, so pollers still show those. */
export function isTransientError(error) {
  return error instanceof NetworkError || transientStatuses.has(error?.status);
}

const refusalStatuses = new Set([401, 403, 404]);
/** Studio refused the read: the session ended, access was lost, or the item is gone. A poll that
 * gets one keeps the refusal on screen in place of the content instead of failing quietly. */
export function isAccessRefusal(error) {
  return refusalStatuses.has(error?.status);
}

const engineErrors = [TypeError, SyntaxError, RangeError, ReferenceError, EvalError, URIError];
const genericFailure = "Studio couldn’t finish that. Refresh the page.";
/** The text a person sees for a failure. Studio and local errors carry written messages. A
 * browser engine error (a TypeError, a JSON SyntaxError, a DOMException) has no meaning for a person. */
export function userMessage(error, fallback = genericFailure) {
  if (!(error instanceof Error)) return fallback;
  if (engineErrors.some((type) => error instanceof type)) return fallback;
  if (typeof DOMException !== "undefined" && error instanceof DOMException) return fallback;
  return error.message || fallback;
}
