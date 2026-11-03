import test from 'node:test';
import assert from 'node:assert/strict';
import { sameMessageAuthor } from './message-author.mjs';

test('consecutive messages share a label only for the same author and route', () => {
  const person = { author: 'Local founder', text: 'First' };
  assert.equal(sameMessageAuthor(undefined, person), false);
  assert.equal(sameMessageAuthor(person, { ...person, text: 'Second' }), true);
  assert.equal(sameMessageAuthor(person, { author: 'Teammate' }), false);
  assert.equal(sameMessageAuthor(person, { ...person, assistant: true }), false);
  assert.equal(sameMessageAuthor({ ...person, sourceId: 'one' }, { ...person, sourceId: 'two' }), false);
  assert.equal(sameMessageAuthor({ ...person, destinationId: 'one' }, { ...person, destinationId: 'two' }), false);
});
