/** The server's limit for free text (ideas, notes, review comments). It counts UTF-8
 * bytes, so CJK and emoji text reach it sooner than a character count suggests. */
export const TEXT_LIMIT_BYTES = 4000;
export const withinTextLimit = (text) => new TextEncoder().encode(text).length <= TEXT_LIMIT_BYTES;
