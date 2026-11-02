import assert from 'node:assert/strict';
import { readdir, readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import test from 'node:test';

async function componentFiles(directory) {
  const entries = await readdir(directory, { withFileTypes: true });
  const groups = await Promise.all(entries.map(entry => {
    const filename = path.join(directory, entry.name);
    return entry.isDirectory() ? componentFiles(filename) : filename.endsWith('.tsx') ? [filename] : [];
  }));
  return groups.flat();
}

test('product dropdowns use the shared picker instead of native select popups', async () => {
  const root = fileURLToPath(new URL('.', import.meta.url));
  const native = [];
  for (const filename of await componentFiles(root)) {
    if (/<select(?:\s|>)/i.test(await readFile(filename, 'utf8'))) {
      native.push(path.relative(root, filename));
    }
  }
  const consent = new URL('../../server/crates/studio-identity/src/agent_access/consent.rs', import.meta.url);
  if (/<select(?:\s|>)/i.test(await readFile(consent, 'utf8'))) {
    native.push('server/agent_access/consent.rs');
  }
  assert.deepEqual(native, [], 'Use PillPicker so the complete dropdown follows the design system.');
});
