'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { effectiveChecks } = require('../src/reviewer-settings');

test('mandatory organization checks are always retained', () => {
  assert.deepEqual(effectiveChecks(['build', 'security'], []), ['build', 'security']);
});

test('projects add optional checks after mandatory ones without duplicates', () => {
  assert.deepEqual(
    effectiveChecks(['build', 'security'], ['lint', 'security', 'license']),
    ['build', 'security', 'lint', 'license'],
  );
});

test('a project cannot remove a mandatory check by omitting it', () => {
  assert.ok(effectiveChecks(['security'], ['lint']).includes('security'));
});
