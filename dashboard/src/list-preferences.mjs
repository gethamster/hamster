export const LIST_LAYOUT_KEY = 'foundry.artifact-layout';
export const normalizeListLayout = value => ['grid', 'list', 'cloud'].includes(value) ? value : 'cloud';
export function readListLayout(storage) {
  try { return normalizeListLayout(storage?.getItem(LIST_LAYOUT_KEY)); }
  catch { return 'cloud'; }
}
export function saveListLayout(storage, value) {
  if (!['grid', 'list', 'cloud'].includes(value)) return false;
  try { storage.setItem(LIST_LAYOUT_KEY, value); return true; }
  catch { return false; }
}
