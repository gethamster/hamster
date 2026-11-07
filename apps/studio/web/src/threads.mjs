// @ts-check
/** @import { ConversationRow } from "./thread-shapes" */
/** The rows a status filter and a search keep.
 * @template {ConversationRow & { description: string, pinned: boolean }} Row
 * @param {Row[]} items
 * @param {string | string[]} filter
 * @param {string} query */
export function filterThreads(items, filter, query) {
 const search = query.trim().toLowerCase();
 const filters = Array.isArray(filter) ? filter : filter === 'All' ? [] : [filter];
 return items.filter(item => (!filters.length || filters.some(value => value === 'Pinned' ? item.pinned : item.state === value)) && [item.title,item.project,item.summary,item.description,item.id,item.stage].join(' ').toLowerCase().includes(search));
}
