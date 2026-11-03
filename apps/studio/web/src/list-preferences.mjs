export const LIST_LAYOUT_KEY = 'studio.artifact-layout';
export const normalizeListLayout = (value, fallback = 'cloud') => ['grid', 'list', 'cloud', 'table'].includes(value) ? value : fallback;
export function readListLayout(storage, key = LIST_LAYOUT_KEY, fallback = 'cloud') {
  try { return normalizeListLayout(storage?.getItem(key), fallback); }
  catch { return fallback; }
}
export function saveListLayout(storage, value, key = LIST_LAYOUT_KEY) {
  if (!['grid', 'list', 'cloud', 'table'].includes(value)) return false;
  try { storage.setItem(key, value); return true; }
  catch { return false; }
}
