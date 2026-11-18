import test from 'node:test';
import assert from 'node:assert/strict';
import { exportHost, exportPrefill, linkedExport } from './source-export-prefill.mjs';

const link = (query) => `#settings/projects/p1/source?${query}`;

test('a settings link fills the export form with its host kind and address', () => {
  assert.deepEqual(
    exportPrefill(link('export=gitlab&remote=https%3A%2F%2Fgitlab.com%2Fteam%2Fapp.git')),
    { kind: 'gitlab', remote: 'https://gitlab.com/team/app.git' },
  );
});

test('unknown kinds, other schemes and credentials in the address are ignored', () => {
  for (const query of [
    'export=svn&remote=https%3A%2F%2Fgitlab.com%2Fa%2Fb.git',
    'export=gitlab&remote=http%3A%2F%2Fgitlab.com%2Fa%2Fb.git',
    'export=gitlab&remote=ssh%3A%2F%2Fgit%40gitlab.com%2Fa%2Fb.git',
    'export=bitbucket&remote=https%3A%2F%2Fuser%40bitbucket.org%2Fa%2Fb.git',
    'export=gitlab&remote=not-an-address',
    'export=gitlab',
    'remote=https%3A%2F%2Fgitlab.com%2Fa%2Fb.git',
  ]) assert.equal(exportPrefill(link(query)), null, query);
  assert.equal(exportPrefill('#settings/projects/p1/source'), null);
});

test('the host to check is shown only for a complete https address', () => {
  assert.equal(exportHost('https://git.example.com:8443/team/app'), 'git.example.com:8443');
  assert.equal(exportHost(' https://github.com/a/b.git '), 'github.com');
  assert.equal(exportHost('http://github.com/a/b'), '');
  assert.equal(exportHost('https://'), '');
  assert.equal(exportHost(''), '');
});

test('a link fills the form only for its own project', () => {
  const hash = '#settings/projects/p1/source?export=gitlab&remote=https%3A%2F%2Fgitlab.com%2Fteam%2Fapp.git';
  assert.deepEqual(linkedExport('/api/orgs/o1/projects/p1/source', hash), { kind: 'gitlab', remote: 'https://gitlab.com/team/app.git' });
  assert.equal(linkedExport('/api/orgs/o1/projects/p2/source', hash), null);
  assert.equal(linkedExport('/api/orgs/o1/projects/p1/source', ''), null);
});
