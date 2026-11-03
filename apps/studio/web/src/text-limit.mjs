/** The server's limit for free text (ideas, notes, review comments). It counts UTF-8
 * bytes, so CJK and emoji text reach it sooner than a character count suggests. */
export const TEXT_LIMIT_BYTES = 4000;
/** Chief messages go only to the agent harness, which accepts up to 32,000 bytes. */
export const CHIEF_MESSAGE_LIMIT_BYTES = 32000;
export const withinTextLimit = (text, limit = TEXT_LIMIT_BYTES) => new TextEncoder().encode(text).length <= limit;
