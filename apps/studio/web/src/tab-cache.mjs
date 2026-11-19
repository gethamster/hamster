// @ts-check
/** A tab-only cache (sessionStorage) for showing a page's last read at once on reload, while
 * its first read refreshes it. Each named slot holds one record, so a slot never grows past the
 * one item open now. Entries are keyed under the signed-in user, as the thread list's cache is.
 *
 * Edge cases it handles, so callers need not:
 * - Schema change: each slot has a `version`, kept with its record. A read of a record with
 *   another version drops it. Raise the version when the cached type changes in a way an older
 *   copy cannot render; deploys that keep the shape keep the cache. `valid` also checks each
 *   record's shape on read, as a second guard.
 * - Corrupt or invalid record: dropped on read.
 * - Blocked, full or failing storage: nothing is kept and nothing throws. A failed write drops
 *   the slot, so an older copy does not outlive a newer read.
 * - Size: a value over `MAX_CHARS` is not kept (and drops the slot), so the cache never takes
 *   the space that pending commands' retry records (`api.ts`) need.
 * - Refusal: a refused read must `forget` its record, so a reload does not show it again.
 * - Sign-out: `clearTabCaches` drops every user's records in this tab.
 *
 * Threads use it first (`App.tsx`, `useAgentConversation.ts`); other pages can adopt it once it
 * proves itself there. */

/** @typedef {{ getItem(key: string): string | null; setItem(key: string, value: string): void; removeItem(key: string): void }} TabStorage */

/** The largest serialized record kept, in characters (sessionStorage holds about 5 M per origin). */
export const MAX_CHARS = 1_000_000;
const PREFIX = 'studio:';
const MARK = ':cache:';
/** One slot of `tabCache`: its name, the version of the shape it keeps, and the check its values pass.
 * @typedef {{ name: string; version: number; valid?: (value: any) => boolean }} Slot */

/** @param {string} userId @param {TabStorage} [storage] */
export function tabCache(userId, storage = globalThis.sessionStorage) {
  const key = (/** @type {string} */ slot) => `${PREFIX}${userId}${MARK}${slot}`;
  const drop = (/** @type {string} */ slot) => { try { storage.removeItem(key(slot)); } catch { /* blocked: nothing kept */ } };
  /** @param {string} slot */
  const record = slot => {
    try { return JSON.parse(storage.getItem(key(slot)) ?? 'null'); } catch { drop(slot); return null; }
  };
  return {
    /** The value kept in `slot` for `id`, or null when none is kept, it has another version or
     * it fails the slot's check. A record of another version, or an invalid one, is dropped.
     * @template T @param {Slot} slot @param {string} id @returns {T | null} */
    read({ name, version, valid = () => true }, id) {
      const kept = record(name);
      if (!kept || kept.id !== id) return null;
      let ok = false;
      try { ok = kept.version === version && kept.value != null && valid(kept.value); } catch { /* a throwing check is a failed one */ }
      if (!ok) { drop(name); return null; }
      return kept.value;
    },
    /** Keeps `value` for `id` in `slot`, replacing what the slot held.
     * @param {Slot} slot @param {string} id @param {unknown} value */
    write({ name, version }, id, value) {
      try {
        const text = JSON.stringify({ id, version, value });
        if (text.length > MAX_CHARS) return drop(name);
        storage.setItem(key(name), text);
      } catch { drop(name); }
    },
    /** Drops `slot`'s record when it is `id`'s.
     * @param {Slot} slot @param {string} id */
    forget({ name }, id) {
      if (record(name)?.id === id) drop(name);
    },
  };
}

/** Drops every cached record in this tab, for every user: on sign-out.
 * @param {TabStorage & { length: number; key(index: number): string | null }} [storage] */
export function clearTabCaches(storage = globalThis.sessionStorage) {
  try {
    const keys = Array.from({ length: storage.length }, (_, index) => storage.key(index))
      .filter(key => key?.startsWith(PREFIX) && key.includes(MARK));
    for (const key of keys) if (key) storage.removeItem(key);
  } catch { /* blocked: nothing kept */ }
}
