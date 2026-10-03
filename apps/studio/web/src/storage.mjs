import { decode, encode } from "./workflow.mjs";
import { addDemoThreads } from "./demo.mjs";
export const storageKey = "system-threads-workflow-v1";
export const backupKey = `${storageKey}:before-workspace-v3`;
export function loadWorkspace(storage, seed) {
  const raw = storage.getItem(storageKey);
  if (raw === null)
    return {
      items: addDemoThreads(seed()),
      notice: "",
      blocked: false,
      raw: null,
    };
  // Preserve the exact bytes before any migration or additive seeding can write.
  if (storage.getItem(backupKey) === null) storage.setItem(backupKey, raw);
  const saved = decode(raw);
  if (!saved)
    return {
      items: [],
      notice:
        "Saved data needs recovery. It has been preserved unchanged; automatic saving is paused.",
      blocked: true,
      raw,
    };
  return { items: addDemoThreads(saved), notice: "", blocked: false, raw };
}
export function saveWorkspace(storage, items, blocked) {
  if (blocked) return false;
  const existing = storage.getItem(storageKey);
  if (existing !== null) {
    if (storage.getItem(backupKey) === null)
      storage.setItem(backupKey, existing);
    if (!decode(existing)) return false;
  }
  storage.setItem(storageKey, encode(items));
  return true;
}
