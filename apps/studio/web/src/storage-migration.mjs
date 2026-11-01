import { decodeConversations } from './conversations.mjs';
import { validResponseOperation } from './decision-request.mjs';

// Recognize persisted Studio record shapes rather than retain product-name aliases.
const uuid = value => typeof value === 'string' && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const strings = value => Array.isArray(value) && value.every(item => typeof item === 'string');
const preference = value => object(value) && ['list', 'tree'].includes(value.view) && ['all', 'goal', 'initiative', 'work'].includes(value.type);
const operation = value => object(value) && uuid(value.operationId);
const parse = raw => { try { return JSON.parse(raw); } catch { return undefined; } };

export function canonicalStorageKey(key, raw) {
  const match = /^([a-z][a-z0-9]*)([.:-].+)$/.exec(key);
  if (!match || match[1] === 'studio') return null;
  let suffix = match[2];
  const value = parse(raw);
  if (suffix === '.appearance' && ['system', 'light', 'dark'].includes(raw)
      || suffix === '.artifact-layout' && ['grid', 'list', 'cloud'].includes(raw)
      || suffix === '-sidebar' && ['collapsed', 'expanded'].includes(raw)
      || suffix === '.thread-list' && preference(value)) return `studio${suffix}`;
  if (suffix.startsWith(':draft:') && strings(parse(suffix.slice(7)))) return `studio${suffix}`;
  if (/^:panels:v1:.+/.test(suffix) && strings(value)
      || /^:panels:v2:.+/.test(suffix) && object(value) && strings(value.order)
        && ['horizontal', 'vertical'].includes(value.orientation) && Number.isFinite(value.ratio)
      || /^:version:.+/.test(suffix) && raw.length > 0) return `studio${suffix}`;
  if (suffix.startsWith('-thread-view:') && object(value) && typeof value.view === 'string'
      && typeof value.draft === 'string' && Number.isFinite(value.scroll)) return `studio${suffix}`;
  if (suffix === '-conversations-v1' && decodeConversations(raw) !== null) return `studio${suffix}`;
  const scoped = /^:([^:]+):(.*)$/.exec(suffix);
  if (scoped && uuid(scoped[1])) {
    const tail = scoped[2];
    if (tail.startsWith('pending:') && operation(value) && typeof value.action === 'string' && object(value.payload)
        || tail.startsWith('operation:') && operation(value) && 'value' in value
        || tail.startsWith('decision:') && object(value) && validResponseOperation(value.operationId) && ['approve', 'decline'].includes(value.decision)
        || tail.endsWith(':chief') && uuid(raw)) return `studio${suffix}`;
    // User-scoped list preferences contain both the outer and inner namespace.
    if (/^[a-z][a-z0-9-]*\.thread-list$/.test(tail) && preference(value)) {
      return `studio:${scoped[1]}:studio.thread-list`;
    }
  }
  if (/^:outbound:[^:]+:[^:]+:revoke$/.test(suffix) && uuid(raw)) return `studio${suffix}`;
  return null;
}

export function migrateStorage(storage) {
  if (!storage) return;
  const pending = new Map();
  // Collect first: storage indexes change when source keys are removed.
  for (let i = 0; i < storage.length; i++) {
    const source = storage.key(i);
    if (source === null) continue;
    const raw = storage.getItem(source);
    if (raw === null) continue;
    const target = canonicalStorageKey(source, raw);
    if (!target) continue;
    const prior = pending.get(target) || [];
    if (prior.some(entry => entry.raw !== raw) && storage.getItem(target) === null) {
      throw new Error('Conflicting saved browser records require recovery before continuing.');
    }
    pending.set(target, [...prior, { raw, source }]);
  }
  for (const [target, entries] of pending) {
    if (storage.getItem(target) === null) {
      storage.setItem(target, entries[0].raw);
      if (storage.getItem(target) !== entries[0].raw) throw new Error('Saved browser state could not be migrated.');
    }
    for (const { raw, source } of entries) {
      // A newer canonical record wins; archive conflicting bytes without reviving
      // them when a completed command later clears its canonical pending key.
      if (storage.getItem(target) !== raw) {
        const archive = `studio:migration-archive:${source}`;
        const existing = storage.getItem(archive);
        if (existing !== null && existing !== raw) throw new Error('Saved browser archive conflicts.');
        storage.setItem(archive, raw);
        if (storage.getItem(archive) !== raw) throw new Error('Saved browser state could not be archived.');
      }
      storage.removeItem(source);
    }
  }
}

export function migrateBrowserStorage(browser) {
  for (const name of ['localStorage', 'sessionStorage']) {
    let storage;
    try { storage = browser[name]; } catch { continue; }
    migrateStorage(storage);
  }
}
