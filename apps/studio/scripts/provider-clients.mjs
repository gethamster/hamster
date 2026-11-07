#!/usr/bin/env node
// Places Studio's subscription sign-in clients, pinned in ../provider-clients.json,
// exactly as their publishers release them: the Codex CLI's GitHub release archive
// and Claude Code's native release binary (the checksum Anthropic's release manifest
// names). Any artifact or executable that differs from its pin is refused.
//
// Usage: node provider-clients.mjs <destination>  (for the platform it runs on)
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { chmodSync, closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, renameSync, rmSync, writeSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const PLATFORMS = { x64: 'linux/amd64', arm64: 'linux/arm64' };
const MANIFEST = fileURLToPath(new URL('../provider-clients.json', import.meta.url));

function fileDigest(path) {
  return createHash('sha256').update(readFileSync(path)).digest('hex');
}

async function download(name, pin, path) {
  const response = await fetch(pin.url, { signal: AbortSignal.timeout(600_000) });
  if (!response.ok) throw new Error(`Official ${name} artifact download failed (${response.status})`);
  const hash = createHash('sha256');
  const output = openSync(path, 'w', 0o600);
  let size = 0;
  try {
    for await (const chunk of response.body) {
      size += chunk.length;
      if (size > pin.bytes) break;
      hash.update(chunk);
      writeSync(output, chunk);
    }
  } finally {
    closeSync(output);
  }
  if (size !== pin.bytes || hash.digest('hex') !== pin.sha256) {
    throw new Error(`Official ${name} artifact differs from its pin`);
  }
}

/** Place every client pinned for `platform` at <destination>/<name>, or none of them. */
export async function placeClients(manifest, platform, destination) {
  if (manifest.schema_version !== 1) throw new Error('Unsupported provider client manifest');
  const work = mkdtempSync(join(destination, '.provider-clients-'));
  try {
    const placed = [];
    for (const [name, client] of Object.entries(manifest.clients)) {
      const pin = client.platforms[platform];
      if (!pin) throw new Error(`No ${name} client is pinned for ${platform}`);
      const artifact = join(work, `${name}.artifact`);
      await download(name, pin, artifact);
      let executable = artifact;
      if (pin.member) {
        execFileSync('tar', ['-xzf', artifact, '-C', work, '--no-same-owner', '--', pin.member]);
        executable = join(work, pin.member);
      }
      if (fileDigest(executable) !== pin.executable_sha256) {
        throw new Error(`Official ${name} executable differs from its pin`);
      }
      chmodSync(executable, 0o755);
      placed.push([executable, join(destination, name)]);
    }
    for (const [from, to] of placed) renameSync(from, to);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [destination] = process.argv.slice(2);
  const platform = PLATFORMS[process.arch];
  if (!destination || process.platform !== 'linux' || !platform) {
    console.error('Usage: node provider-clients.mjs <destination>  (on Linux amd64 or arm64)');
    process.exit(2);
  }
  mkdirSync(destination, { recursive: true });
  await placeClients(JSON.parse(readFileSync(MANIFEST, 'utf8')), platform, destination);
}
