import test from 'node:test';
import assert from 'node:assert/strict';
import { parseThreadCommand, matchingThreadCommands } from './thread-command.mjs';
test('thread commands select immutable creation roles and preserve prompt', () => {
  assert.deepEqual(parseThreadCommand('/goal Improve onboarding'), { threadKind: 'goal', idea: 'Improve onboarding' });
  assert.deepEqual(parseThreadCommand('/initiative Faster setup'), { threadKind: 'initiative', idea: 'Faster setup' });
  assert.deepEqual(parseThreadCommand('/brief Build setup'), { threadKind: 'work', idea: 'Build setup' });
  assert.deepEqual(parseThreadCommand('Build setup'), { threadKind: 'work', idea: 'Build setup' });
});
test('empty and unsupported commands cannot create a thread', () => {
  assert.throws(() => parseThreadCommand('/goal'), /Describe/);
  assert.throws(() => parseThreadCommand('/plan Build setup'), /Choose/);
  assert.throws(() => parseThreadCommand('  '), /Describe/);
});
test('suggestions only match an unfinished leading command', () => {
  assert.equal(matchingThreadCommands('/').length, 3);
  assert.deepEqual(matchingThreadCommands('/in').map(c => c.command), ['/initiative']);
  assert.deepEqual(matchingThreadCommands('/goal something'), []);
  assert.deepEqual(matchingThreadCommands('a /goal'), []);
});
