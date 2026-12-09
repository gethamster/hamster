import test from 'node:test';
import assert from 'node:assert/strict';
import {listConflictPaths, syncModeHelp, syncModeLabel} from './source-export-helpers.mjs';

test('listConflictPaths lists up to five paths then a count', () => {
 assert.equal(listConflictPaths([]), '');
 assert.equal(listConflictPaths(['a.rs', 'b.rs']), 'a.rs, b.rs');
 assert.equal(
  listConflictPaths(['a.rs', 'b.rs', 'c.rs', 'd.rs', 'e.rs']),
  'a.rs, b.rs, c.rs, d.rs, e.rs',
 );
 assert.equal(
  listConflictPaths(['a.rs', 'b.rs', 'c.rs', 'd.rs', 'e.rs', 'f.rs', 'g.rs']),
  'a.rs, b.rs, c.rs, d.rs, e.rs and 2 more',
 );
});

test('syncModeLabel and syncModeHelp format host names including Gitea or Forgejo', () => {
 assert.equal(syncModeLabel('mirror_only'), 'Mirror only');
 assert.equal(syncModeLabel('two_way'), 'Two-way');
 assert.equal(syncModeLabel(undefined), 'Mirror only');

 const mirrorHelp = syncModeHelp('mirror_only', 'Gitea or Forgejo');
 assert.match(mirrorHelp, /Commits made on Gitea or Forgejo stop the export/);

 const twoWayHelp = syncModeHelp('two_way', 'Gitea or Forgejo');
 assert.match(twoWayHelp, /brings commits made on Gitea or Forgejo into Our Git/);
 assert.match(twoWayHelp, /A merge on Gitea or Forgejo skips review/);
});
