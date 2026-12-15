import {PRODUCT_NAME} from './product-name.mjs';

/** Format up to 5 conflicting paths, then a count of the rest (matches server landing::listed). */
export function listConflictPaths(paths) {
 if (!Array.isArray(paths) || paths.length === 0) return '';
 const head = paths.slice(0, 5).join(', ');
 const more = paths.length - 5;
 return more > 0 ? `${head} and ${more} more` : head;
}

export function syncModeLabel(mode) {
 return mode === 'two_way' ? 'Two-way' : 'Mirror only';
}

export function syncModeHelp(mode, host) {
 if (mode === 'two_way') {
  return `${PRODUCT_NAME} brings commits made on ${host} into Our Git, then pushes the result. A merge on ${host} skips review in ${PRODUCT_NAME}.`;
 }
 return `${PRODUCT_NAME} owns the base branch. Commits made on ${host} stop the export until you import them or overwrite them.`;
}
