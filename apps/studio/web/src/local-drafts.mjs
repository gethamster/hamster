export const draftKey = identity => `foundry:draft:${JSON.stringify(identity)}`;
export const readDraft = (storage, key, fallback = '') => storage.getItem(key) ?? fallback;
export const writeDraft = (storage, key, value) => storage.setItem(key, value);
export const clearDraft = (storage, key) => storage.removeItem(key);
export const draftValue = (draft, fallback = '') => draft ?? fallback;

// Shared snapshots keep the same action's composers synchronized across panels.
export function createDraftStore(storage) {
  const cache = new Map();
  const listeners = new Map();
  const emit = key => listeners.get(key)?.forEach(listener => listener());
  const get = key => {
    if (!cache.has(key)) {
      try { cache.set(key,storage().getItem(key)); }
      catch { cache.set(key,null); }
    }
    return cache.get(key);
  };
  return {
    get,
    subscribe(key, listener) {
      const set = listeners.get(key) ?? new Set();
      set.add(listener); listeners.set(key,set);
      return () => { set.delete(listener); if (!set.size) listeners.delete(key); };
    },
    set(key,value) {
      cache.set(key,value);
      try { writeDraft(storage(),key,value); } finally { emit(key); }
    },
    clear(key) {
      cache.set(key,null);
      try { clearDraft(storage(),key); } finally { emit(key); }
    },
    refresh(key) {
      const keys = key === null ? [...cache.keys()] : [key];
      for (const changed of keys) { cache.delete(changed); get(changed); emit(changed); }
    },
  };
}
