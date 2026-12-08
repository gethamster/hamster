import { PRODUCT_NAME } from "./product-name.mjs";

/** fetch() rejected: the network dropped or Studio was unreachable. It is not an ApiError,
 * because the outcome of a mutation is unknown and pending operations must keep their identity. */
export class NetworkError extends Error {
  constructor(options) { super(`You’re offline or ${PRODUCT_NAME} can’t be reached. Check your connection, then try again.`, options); this.name = "NetworkError"; }
}

const transientStatuses = new Set([429, 502, 503, 504]);
/** A failure that may pass on a second try: a dropped network, a rate limit, or a gateway that gave up.
 * Other 4xx or a 500 would fail the same way again, so pollers still show those. */
export function isTransientError(error) {
  return error instanceof NetworkError || transientStatuses.has(error?.status);
}

const refusalStatuses = new Set([401, 403, 404]);
/** Studio refused the read: the session ended, access was lost, or the item is gone. A poll that
 * gets one keeps the refusal on screen in place of the content instead of failing quietly.
 * @param {unknown} error @returns {error is Error & { status: number }} */
export function isAccessRefusal(error) {
  return refusalStatuses.has(error?.status);
}

/** What a failed read shows, from what its caller knows. `shown`: the read's data is on screen.
 * `started`: the person started the read (Try again, Refresh, opening a detail, a reload after their action).
 * - "refused": replace the content with the server's sentence, whoever started the read.
 * - "silent": an automatic refresh failed over data on screen; keep the data and say nothing.
 * - "toast": the person's read failed over data on screen; keep the data and report it in a toast.
 * - "in-place": nothing is loaded; show the reason where the content would be. */
export function failedReadOutcome(error, { shown, started }) {
  if (isAccessRefusal(error)) return "refused";
  if (!shown) return "in-place";
  return started ? "toast" : "silent";
}

const engineErrors = [TypeError, SyntaxError, RangeError, ReferenceError, EvalError, URIError];
const genericFailure = `${PRODUCT_NAME} couldn’t finish that. Refresh the page.`;
/** The text a person sees for a failure. Studio and local errors carry written messages. A
 * browser engine error (a TypeError, a JSON SyntaxError, a DOMException) has no meaning for a person. */
export function userMessage(error, fallback = genericFailure) {
  if (!(error instanceof Error)) return fallback;
  if (engineErrors.some((type) => error instanceof type)) return fallback;
  if (typeof DOMException !== "undefined" && error instanceof DOMException) return fallback;
  return error.message || fallback;
}
