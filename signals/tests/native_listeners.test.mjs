import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const preload = fileURLToPath(new URL('../native/hyperdx-loopback.cjs', import.meta.url));
const temporary = mkdtempSync(join(tmpdir(), 'system-native-listeners-'));
async function freePort() {
  const server = net.createServer();
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const port = server.address().port;
  await new Promise(resolve => server.close(resolve));
  return port;
}
function run(script, environment) {
  const result = spawnSync(process.execPath, [...(process.env.NATIVE_LISTENER_RED ? [] : ['--require', preload]), '-e', script], {
    cwd: temporary, env: { PATH: process.env.PATH, ...(process.env.NODE_V8_COVERAGE ? { NODE_V8_COVERAGE: process.env.NODE_V8_COVERAGE } : {}), ...environment }, encoding: 'utf8', timeout: 10000,
  });
  return result;
}

test('configured API and OpAMP listeners bind only loopback across upstream signatures', async () => {
  for (const shape of ['port', 'host', 'options', 'string']) {
    const port = await freePort(), opamp = await freePort();
    const result = run(`const net=require('node:net');const s=net.createServer();const done=()=>{console.log(JSON.stringify(s.address()));s.close();};const port=Number(process.env.PORT);s.listen(${shape === 'options' ? "{port,host:'0.0.0.0'}" : shape === 'host' ? "port,'0.0.0.0'" : shape === 'string' ? 'String(port)' : 'port'},done);`, { PORT: String(port), OPAMP_PORT: String(opamp) });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout).address, '127.0.0.1');
  }
});

test('named pipes retain upstream meaning', async () => {
  const port = await freePort(), opamp = await freePort();
  const result = run("const s=require('node:net').createServer();s.listen('./'+process.env.PORT,()=>{console.log(JSON.stringify(s.address()));s.close();});", { PORT: String(port), OPAMP_PORT: String(opamp) });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(JSON.parse(result.stdout), './'+String(port));
});

test('malformed and duplicate ports fail before opening listeners', () => {
  for (const environment of [{}, { PORT: '80', OPAMP_PORT: '4320' }, { PORT: '8000', OPAMP_PORT: '65536' }, { PORT: '8000', OPAMP_PORT: '8000' }, { PORT: '8000x', OPAMP_PORT: '4320' }]) {
    const result = run("throw new Error('listener startup should not be reached');", environment);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /HyperDX native .*valid TCP port|HyperDX API and OpAMP ports must differ/);
  }
});

test.after(() => rmSync(temporary, { recursive: true, force: true }));
