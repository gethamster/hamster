import test from 'node:test';
import assert from 'node:assert/strict';
import { repositoryLabel, repositoryShortLabel } from './repository-label.mjs';

const org = 'cc94b1f87bbd407ebb6d6c4f3ce9fb53';
test('an Our Git path reads as the name the person entered', () => {
  assert.equal(repositoryLabel(`system-${org}/demo-app`), 'demo-app');
  assert.equal(repositoryLabel(`system-${org}/chat-made-app-943b5601b2cb80ec97ebd58e0583da1d`), 'chat-made-app');
});
test('other paths are not changed', () => {
  assert.equal(repositoryLabel('acme/widgets'), 'acme/widgets');
  assert.equal(repositoryLabel('system-team/app'), 'system-team/app');
  assert.equal(repositoryLabel(''), '');
  assert.equal(repositoryLabel(undefined), '');
});
test('repositoryShortLabel strips the owner prefix for grouped display', () => {
  assert.equal(repositoryShortLabel('chowed/git-export-test'), 'git-export-test');
  assert.equal(repositoryShortLabel('gethamster/todo-app'), 'todo-app');
  assert.equal(repositoryShortLabel(`system-${org}/demo-app`), 'demo-app');
  assert.equal(repositoryShortLabel('plain-repo'), 'plain-repo');
  assert.equal(repositoryShortLabel(''), '');
});
