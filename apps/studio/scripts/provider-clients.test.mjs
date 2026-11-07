import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { placeClients } from './provider-clients.mjs';

const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');
const HEX = /^[a-f0-9]{64}$/;

let directory, server, origin;
const files = {};

before(async () => {
  directory = mkdtempSync(join(tmpdir(), 'provider-clients-'));
  writeFileSync(join(directory, 'codex-linux'), 'codex executable');
  execFileSync('tar', ['-czf', join(directory, 'codex.tar.gz'), '-C', directory, 'codex-linux']);
  files['/codex.tar.gz'] = readFileSync(join(directory, 'codex.tar.gz'));
  files['/claude'] = Buffer.from('claude executable');
  server = createServer((request, response) => {
    const body = files[request.url];
    response.writeHead(body ? 200 : 404).end(body);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  origin = `http://127.0.0.1:${server.address().port}`;
});

after(() => {
  server.close();
  rmSync(directory, { recursive: true, force: true });
});

function manifest(overrides = {}) {
  const archive = files['/codex.tar.gz'];
  return {
    schema_version: 1,
    clients: {
      codex: { version: '1', platforms: { 'linux/amd64': {
        url: `${origin}/codex.tar.gz`, sha256: digest(archive), bytes: archive.length,
        member: 'codex-linux', executable_sha256: digest('codex executable'), ...overrides.codex } } },
      claude: { version: '1', platforms: { 'linux/amd64': {
        url: `${origin}/claude`, sha256: digest(files['/claude']), bytes: files['/claude'].length,
        executable_sha256: digest(files['/claude']), ...overrides.claude } } },
    },
  };
}

function destination() {
  return mkdtempSync(join(directory, 'out-'));
}

test('places each pinned client as an executable', async () => {
  const out = destination();
  await placeClients(manifest(), 'linux/amd64', out);
  assert.deepEqual(readdirSync(out).sort(), ['claude', 'codex']);
  assert.equal(readFileSync(join(out, 'codex'), 'utf8'), 'codex executable');
  assert.equal(readFileSync(join(out, 'claude'), 'utf8'), 'claude executable');
  assert.equal(statSync(join(out, 'claude')).mode & 0o777, 0o755);
});

test('refuses an artifact, size or executable that differs from its pin, placing nothing', async () => {
  for (const overrides of [
    { claude: { sha256: '0'.repeat(64) } },
    { claude: { bytes: files['/claude'].length - 1 } },
    { codex: { bytes: files['/codex.tar.gz'].length + 1 } },
    { codex: { executable_sha256: '0'.repeat(64) } },
  ]) {
    const out = destination();
    await assert.rejects(placeClients(manifest(overrides), 'linux/amd64', out), /differs from its pin/);
    assert.deepEqual(readdirSync(out), []);
  }
});

test('refuses a platform without pins', async () => {
  const out = destination();
  await assert.rejects(placeClients(manifest(), 'linux/arm64', out), /No codex client is pinned for linux\/arm64/);
  assert.equal(existsSync(join(out, 'codex')), false);
});

test('the shipped manifest pins both clients for every Studio image platform', () => {
  const shipped = JSON.parse(readFileSync(new URL('../provider-clients.json', import.meta.url), 'utf8'));
  assert.equal(shipped.schema_version, 1);
  assert.deepEqual(Object.keys(shipped.clients).sort(), ['claude', 'codex']);
  for (const client of Object.values(shipped.clients)) {
    assert.deepEqual(Object.keys(client.platforms).sort(), ['linux/amd64', 'linux/arm64']);
    for (const pin of Object.values(client.platforms)) {
      assert.match(pin.url, /^https:\/\//);
      assert.ok(pin.url.includes(client.version));
      assert.match(pin.sha256, HEX);
      assert.match(pin.executable_sha256, HEX);
      assert.ok(Number.isInteger(pin.bytes) && pin.bytes > 0);
      if (!pin.member) assert.equal(pin.executable_sha256, pin.sha256);
    }
  }
});
