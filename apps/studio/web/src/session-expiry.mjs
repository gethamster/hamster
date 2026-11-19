export const SESSION_EXPIRED_MESSAGE = "Your session expired. Sign in again; your message is kept.";
/** A signed-in session ended without a sign-out from this tab; the account site words it the same. */
export const SESSION_ENDED_MESSAGE = "Your session ended. Sign in again.";

/** A 401 from the Studio API means the session ended; every other failure keeps its own message. */
export const isSessionExpired = error => error?.status === 401;

export const expiredDraftKey = (userId, threadId) => `studio-expired-draft:${JSON.stringify([userId || "anonymous", threadId])}`;

/** Keep an unsent message across the sign-in screen. Storage may be blocked, so failures are silent. */
export function keepExpiredDraft(storage, userId, threadId, text) {
  if (!text) return false;
  try { storage.setItem(expiredDraftKey(userId, threadId), text); return true; }
  catch { return false; }
}

/** Announced when a message is kept, so the sign-in page says so only then. */
export const EXPIRED_DRAFT_KEPT = "studio-expired-draft-kept";

/** Keep an unsent message for after sign-in and tell the sign-in page that it was kept. */
export function keepDraftForSignIn(storage, userId, threadId, text) {
  if (!keepExpiredDraft(storage, userId, threadId, text)) return;
  window.dispatchEvent(new Event(EXPIRED_DRAFT_KEPT));
}

/** Return the kept message once and forget it, so a later visit does not restore it again. */
export function takeExpiredDraft(storage, userId, threadId) {
  const key = expiredDraftKey(userId, threadId);
  try {
    const text = storage.getItem(key);
    if (text !== null) storage.removeItem(key);
    return text || "";
  } catch { return ""; }
}
