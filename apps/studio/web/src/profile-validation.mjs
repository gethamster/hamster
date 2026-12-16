export const MAX_DISPLAY_NAME_CHARS = 200;

const FORBIDDEN_DISPLAY_NAME_CHARS = /[\u0000-\u001F\u007F-\u009F<>]/;

/** Validates a profile display name, returning an actionable error sentence or null when valid. */
export function validateDisplayName(raw, maxChars = MAX_DISPLAY_NAME_CHARS) {
  const trimmed = raw.trim();
  if (!trimmed) return "Enter a display name.";
  if (Array.from(trimmed).length > maxChars) {
    return `Display name must be ${maxChars} characters or fewer.`;
  }
  if (FORBIDDEN_DISPLAY_NAME_CHARS.test(raw)) {
    return "Display name cannot include control characters or angle brackets (< or >).";
  }
  return null;
}

/** Validates an external account-profile URL before rendering it as an anchor href. */
export function safeAccountProfileUrl(raw) {
  if (typeof raw !== "string" || !raw.trim()) return null;
  try {
    const url = new URL(raw.trim());
    const loopback = url.hostname === "localhost" || url.hostname === "127.0.0.1" || url.hostname === "[::1]";
    if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) return null;
    return url.toString();
  } catch {
    return null;
  }
}
