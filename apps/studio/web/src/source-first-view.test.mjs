import test from 'node:test';
import assert from 'node:assert/strict';
import { firstView } from './source-first-view.mjs';

const empty = { provider: 'github', repositories: [], ourGitAvailable: true, ourGitCreationAvailable: true, ourGitRepositories: [], ourGitCreations: [] };

test('an empty project opens on GitHub when the GitHub app is set up', () => {
  assert.equal(firstView(empty, true), 'github');
});

test('an empty project opens on Built-in Git when GitHub is not set up', () => {
  assert.equal(firstView(empty, false), 'our_git');
  assert.equal(firstView({ ...empty, ourGitCreationAvailable: false }, false), 'github');
});

test('Built-in Git repositories or an unfinished creation keep the project on Built-in Git', () => {
  assert.equal(firstView({ ...empty, ourGitRepositories: [{}] }, true), 'our_git');
  assert.equal(firstView({ ...empty, ourGitCreations: [{}] }, true), 'our_git');
});

test('a project with repositories opens on its provider', () => {
  assert.equal(firstView({ ...empty, provider: 'our_git', repositories: [{}] }, true), 'our_git');
  assert.equal(firstView({ ...empty, repositories: [{}] }, false), 'github');
});

test('without Built-in Git the project stays on its provider', () => {
  assert.equal(firstView({ ...empty, ourGitAvailable: false }, false), 'github');
});
