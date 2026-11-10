import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFile, execFileSync } from 'node:child_process';
import { promisify } from 'node:util';
import { connect } from 'node:net';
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

test('the image download command honors the worker proxy for pinned clients', async () => {
  const dockerfile = readFileSync(new URL('../Dockerfile', import.meta.url), 'utf8');
  const command = dockerfile.match(/^RUN node(.*?) \/src\/apps\/studio\/scripts\/provider-clients\.mjs \/clients$/m);
  assert.ok(command, 'the image must invoke the pinned-client downloader');
  const proxy = createServer();
  let connections = 0;
  proxy.on('connect', (request, socket, head) => {
    assert.equal(request.url, 'clients.invalid:80');
    connections++;
    const upstream = connect(server.address().port, '127.0.0.1', () => {
      socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
      if (head.length) upstream.write(head);
      socket.pipe(upstream).pipe(socket);
    });
    socket.on('error', () => upstream.destroy());
    socket.on('close', () => upstream.destroy());
    upstream.on('error', () => socket.destroy());
  });
  await new Promise(resolve => proxy.listen(0, '127.0.0.1', resolve));
  const out = destination();
  const pins = manifest({ codex: { url: 'http://clients.invalid/codex.tar.gz' }, claude: { url: 'http://clients.invalid/claude' } });
  const code = `import { placeClients } from ${JSON.stringify(new URL('./provider-clients.mjs', import.meta.url).href)}; await placeClients(${JSON.stringify(pins)}, 'linux/amd64', ${JSON.stringify(out)});`;
  try {
    await promisify(execFile)(process.execPath, [...command[1].trim().split(/\s+/).filter(Boolean), '--input-type=module', '-e', code], {
      env: { ...process.env, HTTP_PROXY: `http://127.0.0.1:${proxy.address().port}`, HTTPS_PROXY: '', NO_PROXY: '', NODE_USE_ENV_PROXY: '' },
      timeout: 10000,
    });
    assert.ok(connections > 0, 'the download must reach the configured proxy');
    assert.deepEqual(readdirSync(out).sort(), ['claude', 'codex']);
  } finally {
    proxy.closeAllConnections();
    proxy.close();
  }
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
    // Both Studio image platforms; `cargo dev` also reads a developer machine's own platform.
    for (const platform of ['linux/amd64', 'linux/arm64']) assert.ok(client.platforms[platform], platform);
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
